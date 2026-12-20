# ExecPlan: morphology slimming (synapse record, myelin per axon segment)

Status: Phase A implemented on branch `feat/morphology-slimming` (started off `origin/main`
06bb6590 on 18 Dec 2026, rebased onto edc4014c and merged with 403713ef on 19 Dec). Phase B
is a plan only; it waits for `feat/sparse-recurrent-weights`.
See "Progress and plan changes" for what was measured and what changed from this plan.

## Problem

The owner's rule (18 Dec, `synapse-as-cleft-computation`): a synapse is a cleft computation,
computed and not stored, and an import keeps every neuron and synapse. With
`use_morphology = true` every synapse costs a 128-byte `morphology::Synapse` record. Add about
28 bytes of runner path arrays, a 16-byte index-map entry and a 16-byte receive-list entry,
and before segments the cost is about 190 bytes per synapse. The complete fly brains
(BANC v888, 42.3 M synapses; male CNS v1.0, 125 M) cannot hold their contacts on one node.
Most of the record is redundant:

- a stale weight copy;
- a release probability that is always 1.0;
- a creation-time delay that nothing reads;
- a 16-byte bend point that is drawn only as a flag;
- `isize`/`usize`/`Option<usize>` fields where `u8`/`u32` suffice.

Myelin is stored per synapse, but biologically it wraps the axon's internodes. Every bouton
downstream of a stretch shares that stretch's myelin. Adaptive myelination follows the axon's
own activity (Gibson et al. 2014, Science 344:1252304).

## Inventory

`size_of` is from rustc on x86_64. Heap bytes per synapse were measured with
`examples/runner_equivalence.rs` (`memory_summary`) on the NAO body network in
"Measurements".

### `morphology::Synapse` (128 B to 48 B)

| Field | Before | After | Reason |
|---|---|---|---|
| `kind` | `SynKind`, 1 B | same | |
| `pre_layer`, `post_layer` | `isize`, 8 + 8 B | `u8` each, layer + 1, 1 + 1 B | Layers run from -1 (sensory) to `L` (output sink). A `u8` with offset 1 holds -1..=254, i.e. up to 254 hidden layers. The engine caps growth at `net.max_layers` (default 6, at most 10 in the shipped profiles; the GA draws 2..=6). Out of range panics at construction and is an error at load. |
| `pre_id`, `post_id` | `usize`, 8 + 8 B | `u32`, 4 + 4 B | `SynapseIndexMap` and `axon_path` already key on `u32`. A layer of 2^32 cells would need a 2^64-entry dense matrix. Checked conversion. |
| `pre_site`, `post_site` | `Point3`, 12 + 12 B | same | See "Sites" below: kept exact in RAM. |
| `axon_seg_idx`, `dend_seg_idx` | `Option<usize>`, 16 + 16 B | `u32` with `u32::MAX` = none, 4 + 4 B | Segment lists are per cell; checked conversion. |
| `bend` | `Option<Point3>`, 16 B | `bent: bool`, 1 B | See "Bend". |
| `weight` | `f64`, 8 B | removed | See "Weight". |
| `p_release` | `f32`, 4 B | removed | Always 1.0 and never read. Release follows `NetworkConfig::p_release_default` × neuromodulation (`Runner::should_release`). |
| `delay_ms` | `f32`, 4 B | removed | `to_delay(dist)` or the placeholder 1.0, never read. The live delay is `Runner::syn_delay_and_atten` (the UI tooltip now shows it). |
| `stimuli` | `f32`, 4 B | same | Read by bouton plasticity and neuromodulation. |

The fields became private behind accessors that return the old wide types (`pre_layer() ->
isize`, `pre_id() -> usize`, `axon_seg_idx() -> Option<usize>`, `bent()`) and checked setters.
Construction goes through `Synapse::from(SynapseSpec { .. })`, which has the old field names
and types. Call sites changed mechanically and their arithmetic did not change.

### Runner per-synapse arrays

| Array | Before | After |
|---|---|---|
| `syn_ax_len`, `syn_den_len` | `f32` + `f32` | same |
| `syn_myelin` | `f32`, always allocated | only under `myelin_model = per_synapse_legacy` on a myelinated taxon; otherwise empty |
| `syn_ax_time_scale` (new) | - | `f32`, only while per-segment myelination acts; the hot-path cache of each bouton's myelin time scale |
| `syn_ax_steps` | `usize`, 8 B | `RouteSteps`: `u16` plus an exact overflow map for routes of 65,535 steps or more, 2 B |
| `syn_den_steps` | `usize`, 8 B | removed. `recompute_route_steps` folds the dendritic time into the one route count and always wrote 0 here. |
| `syn_*_map` (`SynapseIndexMap`) | 16 B per entry | same (Phase B) |
| `recv_*` lists | 16 B per entry + 24 B per row | same (Phase B) |

### Segments (not in this change)

`AxonSeg` and `DendSeg` are 72 B each. `AxonSeg.myelin` fits in existing padding, so the size is
unchanged. Each bouton usually owns one axon segment and its contact owns one dendrite
segment, so segments cost more per synapse than the record does (see "Measurements"). The
same treatment applies to them (`Option<usize>` ×2 to `u32` sentinels: 72 B to 48 B; `length`
derivable from the endpoints). It is the next win after Phase B and is left for a follow-up,
because segments are mutated in about 45 places.

## Phase A1: myelin per axon segment (implemented)

### Biology and model

- Myelin lives on `AxonSeg.myelin` in `[0, 1]`. Every bouton downstream of a segment shares it.
- A bouton's axonal conduction time is the sum over its `axon_path` walk of
  `length / velocity(myelin)`, with `velocity = v0 × gain(m)` and
  `gain(m) = min + (max - min) × m` (the existing `aarnn_myelin_{min,max}_conduction_gain`).
  The soma-to-root gap and the bouton's off-segment offset (the fine terminal arbor) are bare.
  The axon initial segment (`AxonSeg::is_axon_initial_segment`: the parentless trunk without
  a bouton) never myelinates.
- Only the axonal time is scaled. The dendritic time and bouton latency are not myelinated.
  The route is quantised once (`myelinated_route_steps`), as the unmyelinated route is.
  Attenuation keeps the legacy `(0.9 + 0.1 × level)` factor, with the bouton's effective level
  (the level whose gain equals its length-weighted time scale).
- Adaptive myelination runs per segment at the same cadence and rates as before. The activity
  is the axon's own presynaptic trace (`x_pre_in` / `x_pre_h`), not the legacy per-synapse
  pre × post product, because myelin follows the axon's firing. ATP stress demyelinates as
  before. Output-layer axons have no downstream boutons and are skipped.
- Onset: when myelination first takes effect (stage policy: Human and ZebraFish at
  `MyelinationStabilization`), every existing non-AIS segment starts at
  `aarnn_myelin_initial`. Segments grown later start bare.
- Taxa without compact myelin (C. elegans, Drosophila, hexapod; `has_compact_myelin`) keep 0
  and never grow it, under either model.
- Action potentials invade every branch (`axon_path` sums each bouton's own walk).
  Branch-point conduction failure is not modelled; it is noted here as a known simplification.
  There is no axon calibre attribute yet, so velocity does not scale with diameter.

### Storage choice

The field sits on `AxonSeg` rather than in a runner vector, because pruning compacts and
reindexes segments, and `from_weights`/`resize_io` merge segment lists. A field moves with
every structural edit for free; a side vector would need remapping at each site. It costs 0 B
(padding) and is omitted from JSON while 0. `rebuild_morphology` carries each axon's mean
level around `from_weights` (`axon_myelin_levels` / `restore_axon_myelin_levels`).

### Switch and migration

- `NetworkConfig::myelin_model: Option<MyelinModel>` takes `per_segment` (the default) or
  `per_synapse_legacy`; the env `NM_MYELIN_MODEL` overrides it at `Runner::new` and at import.
- Legacy files (no `morph_format`, with `syn_myelin`) load onto segments by the rule that best
  keeps each bouton's delay. For each axon the target is `T_b = (A_b + E_b) × u(m_b)`, where
  `A_b` is the bouton's on-segment axonal time, `E_b` its bare time and `u = 1/gain`. Each
  segment's time scale `u_s ∈ [1/max, 1/min]` is fitted by bounded least squares over
  `Σ_b (Σ_s α_bs u_s + E_b - T_b)²`, starting from the per-segment mean, by projected
  coordinate descent (200 sweeps, tolerance 1e-10). `migrate_synapse_myelin_to_segments`
  returns `MyelinMigrationReport` (absolute and relative error mean/p50/p90/p99/max, and the
  histogram of quantised-step differences against the legacy view).
- The legacy per-synapse value cannot always be kept. Boutons sharing a segment with
  different legacy levels have no exact per-segment solution; see "Measurements" for the
  error distribution.
- Switching models at run time (`set_myelin_model`, or `apply_config` with a new model)
  converts in both directions.
- Legacy-model quirk noted, not fixed: on rebuild, the per-synapse `syn_myelin` is prefix-copied
  by index, so after a removal levels shift onto other synapses.

## Phase A2: synapse record (implemented)

### Weight

`Synapse.weight` is a creation-time copy, never updated. Plasticity, scaling and pruning act
on the matrices. Its readers were:

1. `repopulate_matrices_from_synapses`, called only from `move_neuron_to_next_layer`. That
   function zeroed every matrix and refilled it from `syn.weight`, so a layer migration
   reverted every learned weight to its creation value and resurrected pruned ones. **This is a
   behaviour change:** the move now captures each synapse's live matrix weight
   (`Runner::synapse_weight`) before remapping and writes that back. It was never a duplicate
   the simulation needed: the stale copy was the bug.
2. The UI tooltip, which now reads `Runner::synapse_weight` and `Runner::synapse_delay_ms`.
3. `examples/celegans_depth_probe.rs --dump-synapse-gains`, which now emits the matrix weight
   and no `p_release`. `scripts/calibrate_spatial_network.py` reads `p_release` with a default
   of 1.0, which is what the stored value always was, so its numbers are unchanged except where
   the weight's sign changed since creation.

### Bend

The geometry pass (`from_weights`) stored a mid-point when two straight synapse lines nearly
coincided and moving the post site did not separate them. The point depends on the
conflicting partner's ids and on the sites at that moment, so it cannot be recomputed later.
It was never drawn: the renderer used only `bend.is_some()` and computed its own screen-space
offset from the projected endpoints. The runner translated it when somas moved. The record now
keeps the flag (`bent`). The renderer computes the same bend at draw time as before
(`syn.bent().then(...)`, the same formula), so the picture is unchanged. Legacy files map
`bend: {..}` to `bent: true`.

### Sites

The brief asked for sites as a segment index plus an f32 fraction, with a side table for
off-segment sites. `morphology::site_codec` implements the lossless codec. `decode` returns the
endpoints exactly at 0 and 1, and `lerp` otherwise. Each decoded coordinate is monotone in the
fraction, so for each axis `encode` binary-searches the run of fractions in [-8, 8] whose
coordinate has the site's exact f32 bits. It intersects the three runs and checks the result
bit for bit. An empty intersection means no fraction reproduces the site, and the site needs
the side table. Tests cover random segments and grown morphologies.

In RAM the sites stay `Point3`, for two reasons:

1. Sites move independently of their segments: post-site displacement in the geometry pass,
   swaps, migration, `update_synapse_pos`, and spatial forces moving root endpoints. Segment
   endpoints change in about 45 places. A fraction would make a site follow its segment, a
   behaviour change; keeping today's behaviour would mean re-encoding at every one of those
   mutations.
2. The saving is small. The on-segment share depends on the network: about 91 % on the
   grown NAO network, 86 % on the small fixture, and 46 % on a growth-heavy test network
   (see "Measurements"). Packing an on-segment site saves 8 B (a `u32` segment index is already
   stored, so a 12 B `Point3` becomes a 4 B fraction). An off-segment site keeps its 12 B in a
   side table plus an index. At the NAO share, that is about 13 B per synapse, against about
   380 B per synapse of segment records.

The codec is ready for the file format and for Phase B. There, contacts are stored per
sparse entry and sites can be packed once segments stop moving under them (a frozen import).

### Route steps

Deliveries read a spike history of at most 256 frames (`recalc_hist_len_and_resize`), so a
route needs far fewer than 65,535 steps. A tiny `dt` with very slow conduction could still
exceed it, so `RouteSteps` stores `u16::MAX` as an escape into an exact `BTreeMap`. Every
value reads back as computed, and the legacy myelin divide sees the true count.

## Snapshot format and migration

- `SnapshotRuntimeState.morph_format` is 1 for files written by this branch and 0 when absent.
- Synapse records keep their field names. They drop `weight`, `p_release`, `delay_ms` and
  `bend`, and write `bent` only when true. Old records load: the dropped fields are ignored
  (the matrices hold the weights) and `bend` becomes `bent`. Layer and index ranges are
  validated at load.
- `syn_den_steps` is no longer written; old files' copies are ignored. `syn_ax_steps` stays a
  `Vec<usize>` on the wire.
- `syn_myelin` is written only under the legacy model. Format-0 files with `syn_myelin`
  migrate onto segments under `per_segment` (see A1). `AxonSeg.myelin` and
  `myelin_onset_done` are written only when non-zero or true.
- Old builds cannot read new files (the synapse record lacks `weight` and the other dropped
  fields). That is the intended one-way step.

## Phase B (plan only): contacts in sparse-entry order

Prerequisite: `feat/sparse-recurrent-weights` merged (agent aeb3275c). Do not start until told.

- Store the morphology contacts grouped in sparse-entry order. For each matrix (`w_in`,
  fwd/bwd, rec, `w_out`), entry `e` of row `post` (column `pre`) owns contacts
  `contact_offsets[e] .. contact_offsets[e + 1]` (a `u32` CSR over contacts, one offset per
  sparse entry plus one).
- A contact then needs no `pre_layer`/`pre_id`/`post_layer`/`post_id`/`kind`: the matrix, row
  and column imply them. It keeps sites (or codec fractions), segment indices, `stimuli` and
  `bent`. That is 36 B now (two `Point3`, two `u32`, `f32` and a flag), or about 20 B with the
  codec where sites sit on segments.
- `recv_*` become iteration over the row's entries and their contact ranges, and
  `SynapseIndexMap` becomes the entry index found by the row's binary search. The two free
  32 B per synapse.
- Multiple contacts per pair (SONATA has several synapses per connection) map to a range
  longer than one, which today's `SynapseIndexMap` "last one wins" cannot represent.

What the sparse branch must expose:

1. A stable entry index: `entry_of(l, post, pre) -> Option<u32>` and the per-row entry base,
   so `rows[post].idx[k]` is entry `base[post] + k`, with `base` maintained on insert and
   remove.
2. Callbacks or return values from insertion and removal (`insert_entry`, `remove_column`,
   `remove_row`) giving the shifted entry ranges, so the contact CSR can be spliced in the same
   pass.
3. The same storage for `w_in`, `w_out` and fwd/bwd, or a uniform row view (`RowsRef`) for
   all five matrix kinds, since morphology contacts span all of them.
4. Morphology on sparse layers. That branch currently refuses `use_morphology` with a sparse
   layer, so the guard must lift once contacts follow entries.
5. The snapshot: contacts serialised in entry order next to the CSR (`indptr`/`indices`), so
   a load needs no `(pre, post)` lookup.

## SONATA (#166, merged as b1126f17): per-synapse placement

The branch is rebased onto b1126f17. That rebase had no textual conflicts. One test helper
(`axon_path` `random_morphology`) needed main's three new `Soma` fields.

It was rebased again onto 79beaf17 (#177, route lengths refreshed from the geometry). Two
conflicts, both in `RuntimeState` restore in `src/runner.rs`, were resolved in favour of
main: a network that routes through its morphology keeps the rebuilt lengths and steps, and
only a network without one restores the persisted copies, now as `RouteSteps`. The slimming
adds `myelin_onset_done` beside them. Route steps do not depend on myelin, which applies at
delivery, so rebuilding before the myelin state is restored is safe.

What main's import stores per synapse:

- SONATA's own per-synapse columns: `afferent/efferent_section_id`, `section_pos`,
  `section_type`, `segment_id`, `segment_offset`, `center_{x,y,z}` and `surface_{x,y,z}`.
  These stay in the lossless `CircuitStore`, as typed HDF5 values with their source dtype,
  inside `connectome_labels.sonata_store`.
- The runner's `morphology::Synapse` records. These are procedural: `from_weights` makes one
  contact per connection, at the midpoint between the two somas. A SONATA connection carries
  `nsyns` synapses, and the record holds none of their placement.

So the slim record does not duplicate the placement, and the representation stays lossless:

- The snapshot writer and the format-0 migration carry `connectome_labels` through
  unchanged, typed values included.
- `sonata::tests::synapse_placement_survives_slim_snapshots_bit_for_bit` checks this. It runs
  the fixture through import (morphology on), 20 steps, a slim export, a reload and a second
  export. All 22 placement columns of the fixture match the source datasets: equal dtype,
  shape and value bits.
- For the test, the fixture (`crates/aarnn-sonata/src/fixture.rs`) gained the columns it
  lacked: segment ids and offsets, and centre and surface points, on both sides. The values
  are deliberately not round in binary.

When a future import writes SONATA contacts into the record (Phase B: several contacts per
entry):

- Build each contact with `Synapse::from(SynapseSpec { .. })`. Ids above `u32::MAX` and more
  than 254 hidden layers are refused, not truncated.
- A section id becomes the segment index (`u32`).
- `section_pos` is an f32 fraction, which is what `site_codec` stores. Keep SONATA's values
  verbatim in the store. Never re-derive them from a decoded site: the codec's fraction is one
  that reproduces the xyz, not necessarily SONATA's.
- `center_*` maps to `pre_site`/`post_site`. This is exact for an f32 source; an f64 source
  stays in the store.
- `segment_id`, `segment_offset` and `surface_*` have no slot in the record. They stay in the
  store.
- Do not write SONATA's `syn_weight`, `delay` or `u_syn` onto the record. They belong in the
  matrices or the store's columns.

## Import-time morphology on a complete fly (added 18 Dec)

A complete BANC import (188,508 cells, 13.6 M connections) never got past
`Morphology::from_weights(_rows)`. That build runs at import with the `morpho` feature even
when `use_morphology` is false.

### The uniqueness pass

`enforce_unique_geometry` (on by default) checks each synapse segment against the others.
The old broad phase was `SegmentBoxGrid`, with cells of `max(4 eps, 1/64)`. A complete fly
brain normalises into a small corner of the unit cube, so the midpoints of BANC's 13.6 M
contacts fall into only 159 such cells: 86 k contacts per cell on average and 1.0 M in the
densest. That makes about 4e5 candidates per query, or 5e12 box tests.

The cause is density, not long segments. Contacts sit at the soma midpoint, at most
0.0044 (`0.35 synapse_offset`) apart, so their boxes span one or two cells. The `large` list
that every query scans was essentially empty.

`UniquenessIndex` replaces the grid. The pass acts on `j` when both of these hold:

1. The padded boxes overlap.
2. Either `seg_seg_min_dist_sq < eps²`, or `near_colinear_overlap` is true.

Both tests read only the sites before the pass, so the set of such `j` does not depend on
visit order. The index returns exactly that set, ascending and with the same `dist2`, so
every synapse's sequence of actions is unchanged. It holds two supersets:

- Near. A computed distance below `eps` bounds the true distance by
  `near = eps (1 + 1e-4) + 2e-5 (1 + max |coordinate|)`, which covers the f32 rounding. The
  midpoint of the two closest points lies within `near / 2` of both segments. Each segment is
  therefore entered into every cell within `near / 2` of it, piece by piece along its length
  (a 3D supercover, not its bounding box), and two segments closer than `near` share a cell.
  Cells are `2 near` wide.
- Colinear. `near_colinear_overlap` has no distance bound: two parallel segments with
  overlapping boxes count, however far apart. It does need directions within
  acos(0.995) = 5.73°, and `j` at least 5 % as long as `i`.
  - Segments are binned by direction on a cube map with 8 × 8 cells per face. A query
    visits the bins within 5.73° + 0.57° of either sense.
  - Within a bin, segments are binned by padded-box size: a loose grid, one level per
    doubling, entered at the cell of the box's low corner. A query visits only the levels
    whose segments can be long enough.
- Segments with a non-finite coordinate sit in a list that every query scans, and they scan
  everything. With NaN coordinates `near_colinear_overlap` can return true, and the brute
  force accepts that.

The candidates, the conflict test and the order are the pairwise scan's, so the result is
bit-identical. The cost is about the local density. Long segments are handled correctly, but
the colinear part still visits every box-overlapping parallel segment at the right levels:
this is box-based, as the predicate is.

#### Measured on the complete BANC import

The measurements ran on the scratch build of `feat/sparse-recurrent-weights` (c67616c3) with
this index ported, because main cannot load BANC's CSR matrices. They used
`runner_step_bench --steps 1 --warmup 0` on `banc_v888_complete.snapshot.json`, read-only, under
`systemd-run --user --scope -p MemoryMax=20G -p MemorySwapMax=0`. The laptop was shared, with a
load of about 47 on 16 cores. The point-only reconstruction is skipped, because 13.6 M
connections exceed its 50,000 budget.

| Run | Time to first step | Peak RSS |
|---|---|---|
| Uniqueness pass on (the default), with the index | not reached in 60 min (timeout) | 9.46 GB |
| `enforce_unique_geometry: false` added to the file's `net` | 244 s load, 258 s with the step | 11.1 GB |
| 19 Dec: the file unchanged, skipped by provenance (see the decision below) | 83.6 s load, 84.4 s with the step | 5.39 GB |

So the pass is all of the remaining import time.

The 19 Dec row ran on a scratch merge of `feat/sparse-recurrent-weights` (396837f6), main
edc4014c and this branch with the provenance skip, under `heavy-slot` and
`systemd-run --user --scope -p MemoryMax=12G -p MemorySwapMax=0`, with a load of about 25 on
16 cores. The load logged `[import-geometry] uniqueness skipped (connectome provenance)`, and
the first step took 0.70 s. It is faster and smaller than the 18 Dec row for three reasons:
the import builds the morphology once (not twice), the 48 B record, and a less loaded laptop.
The run did not separate those three effects.

An instrumented run of the pass (25 min, then the timeout) built the index in 4.7 s. It then
processed 1,048,576 of the 13,641,085 contacts in 1,144 s:

- 2.24e9 conflicts: 2,136 per contact on average, and at most 14,652.
- 45.5e9 near candidates tested (43,400 per contact), and 61 M colinear candidates (58 per contact).
- At that rate the pass takes about 4 h on this loaded laptop, with about 2.9e10 conflicts in all.

The geometry explains this:

- The contacts sit at soma midpoints, and those occupy 159 cells of 1/64: a mean of 85,666 per
  cell, and at most 1,015,253.
- Within ±0.012 per axis, each contact has 1.27 M others on average (p50 1.31 M, p99 2.52 M).
  That is 1.7e13 box-overlapping pairs, which the old grid tested one by one.

The index removes the box-test blow-up. It cannot remove the conflicts: a bit-identical pass
must act on every one of them. The near index still tests about 20 candidates per conflict,
so finer near cells (with more memory) could gain a few times, but not below the 2.9e10
actions.

Each conflict resolved by the first jitter try moves the contact's post site by the same step,
so thousands of conflicts move it far from where it started. This follows from the code; it
was not measured. At this density the pass cannot separate the contacts in any case.

Options considered:

1. Complete imports set `enforce_unique_geometry: false`, as measured above. It is an existing
   network option.
2. Bound `near_colinear_overlap` by a distance. This changes results.
3. Place each contact on its real neurite (from the SONATA or connectome placement) rather than
   at the soma midpoint. The density problem comes from the midpoint placement.

Decision (19 Dec): option 1, by provenance. A snapshot whose `connectome_labels` mark an
imported connectome (`connectome_provenance`, from #183) and whose `net` does not name
`enforce_unique_geometry` loads with the pass off, and the load logs
`[import-geometry] uniqueness skipped (connectome provenance)`. It is set where #183 backfills
the rewiring flag (`snapshot_metadata_from_raw`, from the fields present in the file). An
explicit `true` in the file still runs the pass. Designed networks are unchanged, and the
colinear test is not bounded. Tests: `connectome_import_geometry_tests`.

#### Follow-up: contacts on real neurites

The skip leaves the contacts where they are: stacked at the soma midpoints, as before. Option
3 removes the density at its source, and would let the pass run (or become unnecessary):

- Place each contact at its reconstructed position on the pre and post neurites. For BANC the
  candidates are its per-synapse coordinates, or its neuron skeletons with each contact snapped
  to the nearest skeleton segment of both cells. Male CNS v1.0 has the same kinds of data.
- Both need data this repository does not hold yet. Fetching it (size, licence, where it
  lives) is the user's decision; nothing is fetched here.
- The import would write the sites into the stored morphology, so a reload keeps them. The
  per-contact record (Phase B) and the lossless site codec fit this: a site on a segment costs
  one fraction.
- Measure the uniqueness pass again on the placed contacts before deciding whether a
  connectome should still skip it.

Tests (`morphology::tests`):

- `uniqueness_index_finds_every_conflict` compares the index with the pairwise scan for every
  segment. The segment sets are a BANC-like dense packing (with coincident, zero-length, NaN
  and infinite contacts), mixed short and volume-spanning segments, and bundles of long
  parallel tracts on both sides of the angle limit. Each set runs at eps 1e-4, 0.0015, 0.004
  and 0.03. Every `(j, dist2 bits)` list must be equal.
- `uniqueness_pass_matches_the_pairwise_scan` builds the same network with the pass on, and
  with the pass off followed by the pairwise pass applied to the result. Every site's bits and
  every `bent` flag must be equal.

### Skipping the build when `use_morphology` is false

The build is kept, and relies on the index. With `use_morphology == false`:

- **Developmental pruning** counts each hidden cell's boutons from `morph.synapses` and its
  segments, and it is not gated by `use_morphology`. An empty morphology would delete one
  cell per pruning interval from `RefinementPruning` on. This is the blocker.
  `aarnn-connectome-import` works around it for imports by setting the interval to 1e12.
- **Distributed placement** (`distributed.rs` ~3937) takes soma positions from the saved
  morphology.
- **Snapshots** always write `morph: Some(..)`. An empty one saved would make the next load
  skip the rebuild, even with `use_morphology` turned on.
- **Turning `use_morphology` on at run time** rebuilds only the synapse maps.
- **Morpho growth** (`morpho_growth_enabled`, the default) drives `evolve` and the
  stimuli boost from the first step.
- **Display**: the Anatomical display, the UI neuron detail and the neuromodulation ATP
  figure read the morphology.

A lazy or skipped build therefore needs these fixed first. The safe condition would be both
`use_morphology` and `morpho_growth_enabled` false, with a build whenever either is turned
on.

An import without a saved morphology used to build it twice: at the import
(`rebuild_morphology`) and again in `reset_with_morphology_rebuild`. Nothing read the first
one, and `from_weights` reads neither the old arbor nor a random generator, so the import now
leaves the build to the reset (19 Dec). The first build had also set the history length before
the reset sized the output history, and the build resizes that history only when the length
changes, so the import now sizes it after the reset. A gdb count of `rebuild_morphology`
calls for one import gave 3 before (`Runner::new`, the import, the reset) and 2 after.

Hash check: `runner_step_bench --steps 1 --warmup 0 --write-snapshot`, the committed head
(a741265d) against the working tree, sha256 of the written snapshot (first 16 hex digits):

| Network | Myelin model | Before | After |
|---|---|---|---|
| NAO Core (`use_morphology` false, point-only reconstruction) | default | `3d9bb898e8296bea` | same |
| NAO body (`nao_webots_body`, seed 7 added) | default | `0df06899df402c65` | same |
| NAO, stage 13 Human (seed 7 added) | `per_segment` | `01630bc2d8f35398` | same |
| NAO, stage 13 Human (seed 7 added) | `per_synapse_legacy` | `d29b4961e283fcda` | same |
| small stage-13 net | `per_segment` | `2cf4312d78d962a9` | same |
| small stage-13 net | `per_synapse_legacy` | `9c4afc58dd66f541` | same |
| Seung lab zebrafish (about 48 k connections, seed 7 added) | default | `2812c8609515704c` | same |

The "after" build also had the route-index changes below; every snapshot is byte-identical.

Fixed alongside: an import now clears `myelin_onset_done`. Otherwise a runner that had
myelinated a previous network carried that network's axon levels onto the new one by index,
and skipped the new network's onset.

### Point-only reconstruction

This section and the next describe this branch's own router. #173 replaced the router on main
with another indexed one, and the merge takes #173's (see "Merged with #173" below).

`reconstruct_point_only_connectome` ran under a 50,000-connection budget. 43,690 connections
took more than 7 minutes. These were the quadratic parts:

| Part | Before | After |
|---|---|---|
| Soma density | every neuron against every neuron | grid with cell = `density_radius_mm` |
| Neuron lookup per connection | linear `find` | map to the first index with that id |
| Foreign soma check per candidate segment | every soma | soma grid, cells within reach of the segment |
| Reserved-route check | every reserved segment | each reserved segment entered into the cells within `2 r + clearance` of it; a candidate visits the cells along its centre line |
| `MorphologyState::validate` | paths × elements owner/kind scan | one set of (owner, kind) |

Every check is an `any` or a count, so visit order cannot change it, and each grid holds a
superset of the exact test. The routing stays serial, because each route reserves volume for
the next.

The candidate checks now run lazily, in their original order. Previously the own-route and
foreign-soma checks ran even for a candidate that had already left the environment.

Cells are visited in place, with an early exit on the first hit. They used to be collected,
sorted and deduplicated first. Cell keys are mixed `u64`s in a map with an identity hasher; a
shared key only adds candidates. Non-finite geometry falls back to the full scans.

Benchmark: the designed NAO Core import (1,314 cells, 33 k synapses,
`nao_vision_core.network.json` from the E/I work). It ran `runner_step_bench --write-snapshot`
with `RAYON_NUM_THREADS=4`, on the same scratch build, with only `morphology_contract.rs`
changed:

| Build | Import | Peak RSS | Snapshot |
|---|---|---|---|
| Full scans (main) | 243 s | 202 MB | reference |
| Grids | 126 s | 791 MB | byte-identical (sha256 `6bcaee2b…`) |
| Grids, streamed cells | 35 s | 594 MB | byte-identical |

A gdb sample of the grid build put the time in `segment_cells` sorting and in SipHash, which
the streamed version removes. What is left is the cell walk itself. All four samples were in
`OccupiedIndex::conflicts` and two in `SomaIndex::hits`: long route segments walk many small
cells (the cell is twice the clearance reach).

#### Route-index memory and the budget (19 Dec)

The streamed build peaked at 594 MB where the full scans peaked at 202 MB. Almost all of it
was the route index: each reserved segment was entered into tens of cells, in a `Vec` per
cell (about 80 bytes for a cell holding one or two segments). Two changes, each with the
same result, since any cell layout gives the same `any`:

- the cells' lists live in one arena (`CellLists`: each cell's newest entry in the map, each
  entry its cell's next older one; 8 bytes an entry);
- the cell is 8 reaches wide instead of 2, so a segment enters far fewer cells.

Measured on the same laptop (about 10 of 16 cores busy with other work), `runner_step_bench
--steps 1 --warmup 0` without `--write-snapshot`, `RAYON_NUM_THREADS=4`. "Own" is the peak
less the same import with the reconstruction skipped (`NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1`).

| Network (connections) | Full scans (main) | Streamed, `Vec` cells | Arena, 8-reach cells |
|---|---|---|---|
| NAO Core (33 k) | 180 s, own 12 MB | 12 s, own 491 MB (2 reaches) | 11 s, own 13 MB |
| Seung lab zebrafish (about 48 k) | 573 s, own 16 MB | not run | 9 s, own 21 MB |
| BANC bio, 12 k cells (718 k) | not run | not run | 111 s, own 230 MB (4 reaches, split) |
| male CNS bio, 12 k cells (1.23 M) | not run | not run | 270 s, own 336 MB |

Other variants gave the same snapshots and similar numbers: the arena at 2 reaches (NAO Core
own 254 MB), and splitting the reach between the entry and the query at 4 reaches (NAO Core
own 21 MB, male CNS 267 s). 8 reaches without a split is the simplest.

#### Merged with #173 (19 Dec)

#173 (merged as 403713ef) replaced the same quadratic router on main with a uniform-grid
broad phase and fixed 64-connection batches. Each batch is planned in parallel against a
frozen index, then committed in order, with progress and cancel hooks. The merge takes #173's
router and `morphology_contract.rs` whole. This branch's grids, the `CellLists` arena and the
8-reach cells are gone, and so is their test. What stays on top: the budget (below), its
error message, and one morphology build per import.

Both routers were measured before this branch's was dropped, on the same laptop in one
sitting. The runs used `runner_step_bench --steps 1 --warmup 0` without a snapshot write,
under `MemoryMax=12G`; "own" is the peak less the same import with the reconstruction
skipped. Each build's stored reconstruction was hashed (`--write-snapshot`, then sha256 of
`procedural_reconstruction`), and the two builds agree on both networks (NAO Core
`ce9902c5c6211bc1`, zebrafish `93ab3f8e829cf884`).

| Network (connections) | Threads | This branch's router | #173's router |
|---|---|---|---|
| NAO Core (33 k) | 4 | import 16.0 s, own 12 MB | import 32.9 s, own 12 MB |
| NAO Core | 16 | 20.3 s | 31.9 s |
| zebrafish (about 48 k) | 4 | 9.5 s, own 20 MB | 31.9 s, own 21 MB |
| zebrafish | 16 | 11.9 s | 33.1 s |
| male CNS bio (1.23 M) | 16 | 306 s, own 336 MB (an earlier run, same day) | 705 s, own 371 MB (load 45 to 74) |

The load average was 22 to 32 on 16 cores for the NAO Core and zebrafish rows.

- Memory: #173's cells are about one route segment long (at least 8 × (radius + clearance)),
  and its index already holds NAO Core in 12 MB, the same as the arena. The arena's gain
  (491 MB to 13 MB) was over this branch's own 2-reach `Vec` cells, so porting it into #173's
  router saves nothing. It is not ported.
- Time: #173's `morph/reconstruct/routes` is 30.0 s of NAO Core's 32.6 s import. On this
  loaded laptop it used about 2 of 16 cores (203 % CPU at 16 threads). This branch's serial
  router was 1.6 to 3 times faster. A faster broad phase inside #173's batches is a follow-up,
  not part of this change.
- The cap: the male CNS routed under #173's router at 0.30 KB of own memory per connection,
  inside the 1 KB per connection that the requested budget assumes. So the 1,250,000 cap
  stays. Routing took 674 s of the 705 s import, on a laptop with a load of 45 to 74. That is
  the cost of a requested reconstruction, off the step loop; the automatic budget stays
  50,000.

An import still reconstructs at most 50,000 connections automatically, on every machine
(decided 19 Dec). The three reasons:

- A larger reconstruction would put display-only data into every snapshot, backup, owner
  shard and transfer: about 460 bytes of JSON per connection (NAO Core: 45.4 MB to 59.1 MB),
  so about +330 MB for BANC bio and +560 MB for male CNS.
- A snapshot's contents must not depend on the memory headroom of the machine that imported it.
- Routing the male CNS adds 270 s (this branch's router) to 674 s (#173's, under load) to its
  import, which goes against the non-blocking rule.

A larger reconstruction runs only when it is requested:

- `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS` (0 = no limit), as before.
- `Runner::request_point_reconstruction()`, the resource tier. It is a hook for the UI and
  MCP (no action built yet), synchronous and serial, so it runs off the step loop. Its budget
  comes from `point_reconstruction_budget`:
  - at most 1,250,000 connections. The male CNS (1,228,346 connections, about that value;
    under `heavy-slot` and `MemoryMax=12G`) routed in 270 s and imported in 306 s with this
    branch's router, against 29 s without the reconstruction; with #173's router it imported
    in 705 s under a heavy load, at 371 MB of own memory (see "Merged with #173"). The old worst case, the zebrafish at the old budget,
    took 573 s. Time per connection was 0.15 to 0.3 ms on all four networks, a little
    super-linear between BANC and male CNS;
  - at most an eighth of the memory headroom (the tighter of the cgroup limit and MemAvailable,
    less `NM_MEM_RESERVE_MB`) at 1 KB per connection. That is 2.5 to 4 times the measured
    0.27 to 0.4 KB; on a 12 GB node with 8 GB free it comes to about 900 k;
  - never below 50,000.
- When a requested reconstruction runs, its tier and budget are recorded in the snapshot
  (`procedural_reconstruction_budget`; absent for the automatic budget, so those snapshots
  are unchanged). A reload routes with the recorded budget on any machine, if the stored
  anatomy is stale or missing; a valid stored reconstruction is reused. The environment
  variable still wins. A network imported next does not inherit another network's request.

More cores do not raise the budget. Each route reserves volume for the next; #173 plans a
batch in parallel but commits it in order, and on this laptop it used about two cores. The reconstruction is per-connection detail for display and export, like
a deeper morphological tier: a network above the budget keeps every neuron and synapse and
goes without the derived anatomy.

Tests: #173's `indexed_batched_reconstruction_matches_the_sequential_reference`,
`reconstruction_is_identical_for_every_thread_count` and the progress and cancel test cover
the router (this branch's `point_only_reconstruction_grid_matches_the_full_scans` went with
its router). `point_reconstruction_budget_tests` checks the resource budget's bounds,
the order of the requests (environment, recorded, automatic), and that a requested budget
is recorded, kept by a reload with or without the stored anatomy, and not inherited by the
next network.

## Follow-up: per-network evolve state (19 Dec)

`Morphology::evolve` kept its call count (which paces the contact-search tuning update and
its log, every 100th call) and the tuning itself (`ema`, `dev`, `cap_scale`, `skip_bias`) in
process-wide statics. Every network in a process advanced and adapted the same copy, so a
network's growth depended on what else evolved beside it: GA individuals, the networks of a
multi-network node, a UI copy beside a worker. That breaks the isolated-networks rule.

The state is now `morphology::EvolveState`, one per `Runner`, passed to `evolve` by the
caller. The background (async) evolve takes a copy and returns it with its result, and the
runner adopts it only with an accepted result, so state and morphology stay together.

It is saved in the snapshot's runtime state (`runtime_state.morpho_evolve`), not reset on
import. A durable worker re-imports its network from the shard owner before every
transition (`step_and_commit_durable_with_outbox`), and the owner stores and serves exactly
the bytes the worker committed after the previous one (its transition is the committed
payload). Reset on import, the count would never reach 99 there and the tuning would never
adapt; persisted, the next refresh restores the worker's own latest state. An import
without the field (a configuration, a network that never evolved, a snapshot from an older
build) starts from the initial state, never from the state the runner's previous network
left. A network that never evolved writes no field, so such snapshots are byte-identical to
before. A non-finite tuning is written as the initial one (JSON would write `null`, which
no load accepts). `snapshot_fingerprint` ignores the runtime state, so the field never
looks like a configuration change.

Differences from the statics, single network:

- None in a process with one network evolving on the stepping thread (parity below).
- A network restored in a new process (a restarted worker, a reloaded snapshot) resumes
  its count and tuning; the statics restarted from zero and the initial tuning.
- Async evolve: an evolve whose result is discarded (the topology changed meanwhile) no
  longer advances the count. Async evolution is timing-dependent and not bit-reproducible
  either way.

`with_private_evolve_state` (from #188, also on `fix/synaptic-ei-channels`) is kept as a
plain call, so its callers need no change; it no longer has state to isolate.

Tests:

- `runner::evolve_state_isolation_tests::two_networks_evolving_in_turn_grow_as_each_does_alone`:
  two networks evolving in turn for 110 calls each match the one evolving alone, in state and
  morphology, past the tuning update on call 99. The same network handed a starved tuning
  grows differently, which checks that the state decides growth. A 50-call shift of the
  count changes nothing in a network this small.
- `runner::evolve_state_isolation_tests::an_import_restores_the_networks_own_state`: a
  snapshot without the field gives the initial state, and one with it restores it into a
  runner that evolved another network.
- `runner::evolve_state_isolation_tests::a_network_refreshed_from_its_snapshot_every_step_evolves_on`:
  260 steps of 10 ms, each one exporting the network, importing it back and then stepping.
  The count reaches 100 or more, equals that of a network that is never re-imported (what
  the statics gave a lone network), and the tuning adapts. Both runs reached 260 calls. The
  tuning values differ a little (`ema` 3.23 against 3.02). The reference network is never
  imported, and its growth differs from the imported one's. The state itself round-trips
  exactly: in the durable test below, where both networks start from an import, the states
  are identical.
- `distributed::tests::durable_refreshes_keep_the_networks_evolve_state`: a durable managed
  network and one without an owner start from the same snapshot, whose count is set to 97,
  and run 8 refresh, step and commit cycles. The durable count passes 100 and equals the owner-less
  one, and the update on call 99 happens under the owner. An import of the owner's served
  snapshot restores the same state. The durable and owner-less states were identical,
  tuning included: 105 calls here, and 111 in an earlier run of 16 cycles from 95 calls
  reached by stepping. There are 8 cycles, not
  hundreds, because the legacy owner rewrites its whole store on every commit, and the
  store grows by the snapshot on every commit: 15 commits of a 0.66 MB network took 18
  minutes and 78 MB in a debug build.

Parity, main da2fd580 against this branch, `runner_equivalence`, 2000 steps,
`NM_MORPHO_ASYNC=0`, the same model on both sides:

| Network | Spikes | State | Delays | Snapshot (base / head without `morpho_evolve`) | Evolve calls |
|---|---|---|---|---|---|
| Default config, 2 × 48 hidden, growth and morphology | `2388235cdaf22adc` | `71f898bd87d0dee6` | `f328ac08e986c2b6` | `d7130931baf7c895` | 222 |
| NAO (`nao_webots_body.network.json`) | `51e930f249d9454c` | `e12a8d70728a7477` | `431a83b9888623ad` | `6e18588c558a5b33` | 222 |
| NAO, per-segment myelin | `bb93c8c8d5e59746` | `095a9ae0f245b070` | `1dedf9b2c0c2ff9e` | `b41a2fa916fba015` | 153 |

Every digest is the same on both sides. The head snapshot differs from the base one only by
the added field (110 bytes, 104 on the myelin run). Removing it gives the base bytes and
digest. Each run passes at least one tuning update (calls 99 and 199), and the tuning it
writes matches the logged values. A first version, which reset the state on import and did
not save it, also matched the base snapshot digests exactly. It was replaced because of
the durable refresh.

## Test matrix

| What | How |
|---|---|
| Non-morpho bit identity | `cargo test --test phase0_baseline` (golden FNV digest of the standalone sim) |
| Morpho parity where nothing should change | `examples/runner_equivalence.rs` base (06bb6590) against head: spikes and state digests, 2000 steps, growth and morphology on, `NM_MORPHO_ASYNC=0`; also from a base-exported snapshot |
| Legacy myelin model parity | the same, stage 13 Human with `NM_MYELIN_MODEL=per_synapse_legacy` |
| Per-segment drift | the same, default model: digests differ; report route-delay changes (`--dump-delays`) |
| Myelin unit tests | `runner::myelin_model_tests` (segment scaling, cache parity, activity rule, invertebrates, legacy, round trip, migration, switching) and the existing legacy myelin tests pinned to `per_synapse_legacy` |
| Record and codec | `runner::morphology_slimming_tests` (48 B record, legacy record load, slim save, setters, route steps, codec exactness, codec over grown morphologies, matrix weights) |
| Old-format fixture | `runner::morphology_slimming_tests::format0_snapshot_loads_through_migration` on `tests/fixtures/morph_format0_snapshot.json` (exported by the base build) |
| CI sets | `cargo test --locked --all-features --lib runner::tests::`, `--lib`, `--test '*'`, clippy `--all-features --lib --bins` |

## Measurements

All runs used `examples/runner_equivalence.rs` with `NM_MORPHO_ASYNC=0` and
`NM_DISABLE_OPENCL=1`, under `systemd-run --user --scope -p MemoryMax=12G`. The base is
06bb6590, built from a detached worktree with the same probe.

### Bytes per synapse

NAO body network (`configs/networks/nao_webots_body.network.json`, 500 steps): 4,758
synapses (Vec capacity 8,192), 14,017 axon segments and 7,098 dendrite segments. Heap bytes are
divided by the synapse count.

| Item | Base | Head |
|---|---|---|
| `size_of::<Synapse>()` | 128 | 48 |
| morphology synapses (with 1.72x capacity slack) | 220.4 | 82.6 |
| path caches (`syn_ax_len`, `syn_den_len`, `syn_myelin`, steps) | 28.0 | 10.0 |
| `SynapseIndexMap`s | 16.0 | 16.0 |
| receive lists | 23.1 | 23.1 |
| **synapse-related total** | **287.5** | **131.7** |
| the same at exact capacity | 195.1 | 97.1 |
| axon segments (72 B each) | 257.6 | 257.6 |
| dendrite segments (72 B each) | 121.0 | 121.0 |
| all runner heap, including matrices | 794.8 | 639.0 |

- The snapshot JSON shrank from 12.94 MB to 12.53 MB.
- RSS was about 49 MB in both builds; the network is too small for the change to show.
- The path caches add 4 B on a myelinating network: `syn_ax_time_scale` under `per_segment`,
  or `syn_myelin` under `per_synapse_legacy`.

### Parity, base against head

| Run | Spikes | State | Route steps |
|---|---|---|---|
| NAO, not myelinating, 500 steps | same | same | same |
| NAO, `use_morphology` and morpho growth off, 1,000 steps | same | same | same |
| 2x48 hidden, morphology and growth on, 2,000 steps | same | same | same |
| NAO, stage 13 Human, `per_synapse_legacy` | same | same | same |
| small stage-13 net (fixture source), `per_synapse_legacy`, 300 steps | same | same | same |
| NAO, stage 13 Human, `per_segment` | differ | differ | 1 of 4,757 differs; attenuation ratio median 0.974, range 0.885 to 1.076 |
| small stage-13 net, `per_segment`, 300 steps | same | differ | all 148 same; attenuation up to 1.076 |

- Snapshot digests always differ, because the format changed.
- Configurations that start from the default config with `use_morphology = false` and
  morpho growth on are not deterministic even on the base build. The initial morphology build
  gave 892, 903 and 944 synapses in three base runs with the same arguments, so those runs
  cannot serve as parity evidence. Runs from a network file, and default-config runs with
  `use_morphology = true`, repeat exactly. Two base runs of each gave identical digests.
  - Cause (19 Dec): `Runner::new` draws the initial weights with
    `build_network(&net_actual, &mut rand::rng())`, the thread-local generator seeded from
    entropy. With AARNN and `use_morphology = true` those weights are zeroed straight after
    (the morphology grows them), so only `use_morphology = false` keeps the random draw. Two
    runs already differ at step 0, in `w_in`, `w_out`, `w_hh_*` and the morphology built from
    them; the topology is the same. `RAYON_NUM_THREADS=1` does not change this.
  - It is not the seedless snapshot import that #181 fixes (`UNSEEDED_SNAPSHOT_RNG_SEED`):
    that covers `import_snapshot`, and these runs never import. Not fixed in this branch.
  - `NetworkConfig` has no seed field: `rng_seed` exists only at the top level of a snapshot.
    So the default config carries no seed, and `Runner::new` has none to use. Its own
    generator (`fastrand::Rng::new()`) and the first sensory weight (`fastrand::f64()`) are
    entropy-seeded too. Seeding `Runner::new` would need a new seed input.

### Final parity and tests (19 Dec, rebased onto main d068d34b)

The base build is main d068d34b, with the head probe (less its `site_census` line, which main
does not have). The head runs with `NM_MYELIN_MODEL=per_synapse_legacy`. Digests are FNV-1a
64, base = head in every row.

| Run | Spikes | State | Delays | Route steps |
|---|---|---|---|---|
| 2x48 hidden, morphology and growth on, 2,000 steps | `2388235cdaf22adc` | `71f898bd87d0dee6` | `f328ac08e986c2b6` | 9 of 9 same |
| NAO body, 500 steps | `0fb6b6c31c1eb87a` | `bb2810feebdb03a8` | `9beb0a80b9222488` | 4,758 of 4,758 same |
| NAO, stage 13 Human, 500 steps | `5c55e5175e95bcd0` | `7d12fd2d40443bff` | `a27e24084d603ce7` | 4,757 of 4,757 same; attenuation ratio 1.0000 |

Against 3e63242b (#181), every row is again the same on both sides. Spikes and delays keep
the digests above. The NAO state digests are `a43736f8de590200` (body) and
`0e8b411e0f1a251b` (stage 13) on both sides: #181 seeds the import of a file without a seed,
and the NAO file has none. #183 and the provenance skip act only on connectome imports, and
none of these runs is one.

Against 403713ef (#173, after the merge), every row is again the same on both sides, with
the digests of the 3e63242b run.

Tests on the merged head (`UCX_VFS_ENABLE=n`): lib 1,278 passed and 5 ignored, with one
failure under a load of about 70 on 16 cores:
`distributed::nonblocking_tests::slow_steps_never_starve_heartbeats_rpcs_or_spike_receive`
(snapshot rpc p99 570 ms against its 400 ms bound). Alone it passed three times out of
three (snapshot rpc p99 61 to 106 ms). The test is load-sensitive on main too, and this
branch does not touch the distributed code. Integration: 33 binaries, 200 passed. `web_ui`
71, `aarnn-sonata` 26, `phase0_baseline`, doc tests and clippy (`--all-features --lib
--bins`) all passed.

Tests on the head rebased onto d068d34b (`UCX_VFS_ENABLE=n`): lib 1,258 passed, 5 ignored; integration 33
binaries, 200 passed; `web_ui` 71; `aarnn-sonata` 26; `phase0_baseline` passed; doc tests and
clippy (`--all-features --lib --bins`) clean.

### Myelin migration error

The error is each bouton's axonal delay under the migrated per-segment myelin minus its delay
under the legacy per-synapse value. "Steps" is the change in the quantised route.

| Network | Synapses | Segments | Mean ms | p50 | p90 | p99 | Max | Steps |
|---|---|---|---|---|---|---|---|---|
| NAO stage 13, base export | 4,756 | 10,948 | 0.124 | 0.089 | 0.252 | 0.286 | 0.314 | all 0 |
| small stage-13 net, base export | 148 | 563 | 0.125 | 0.094 | 0.287 | 0.324 | 0.328 | all 0 |
| growth-heavy unit test, least squares | 297 | 257 | 0.251 | 0.257 | 0.274 | 0.277 | 0.279 | 113 at 0, 184 at +1 |
| growth-heavy unit test, segment mean | 297 | 257 | 0.251 | 0.257 | 0.274 | 0.277 | 0.279 | 113 at 0, 184 at +1 |

- In the growth-heavy network, routes are dominated by latency. The legacy model divided the
  whole step count, latency included, by the myelin gain. The per-segment model myelinates only
  the axon, so those routes lose the speed-up on latency: the relative error has mean about
  1.002 and maximum 1.20.
- A bouton with no axon segment of its own cannot carry segment myelin. In the three-synapse
  chain test, such a bouton is off by 3.96 ms (+5 steps).
- Least squares and the segment mean agree to within 1e-4 ms on these networks. Load uses least
  squares, which starts from the segment mean and only lowers the squared error.

### Sites

`Morphology::site_census` counts sites that the codec encodes exactly as a fraction of their
segment.

| Network | Pre on / off / none | Post on / off / none | On-segment share |
|---|---|---|---|
| NAO, 500 steps | 4,259 / 499 / 0 | 4,387 / 175 / 196 | 91 % |
| small stage-13 fixture | 108 / 40 / 0 | 147 / 1 / 0 | 86 % |
| growth-heavy test, 300 steps | 40 / 111 / 0 | 99 / 52 / 0 | 46 % |

The NAO and growth-heavy counts came from the earlier codec, which searched ±8 ulps around a
projection. The exact codec in the final commit only finds more, so these shares are lower
bounds.

## Memory projections

The projections use the analytic per-synapse bytes, without Vec slack: `Synapse`, the path
arrays, one index-map entry and one receive entry. A bulk import should reserve the exact size,
or the slack seen above (up to 2x on the record) comes back.

| | Record | Paths | Index map + receive | Total | BANC v888 (42.3 M) | Male CNS v1.0 (125 M) |
|---|---|---|---|---|---|---|
| Before | 128 | 28 | 32 | 188 B | 7.95 GB | 23.5 GB |
| Phase A (this change) | 48 | 10 | 32 | 90 B | 3.81 GB | 11.3 GB |
| Phase B (plan) | about 40 per contact | 10 | 4 (contact CSR offset) | about 54 B | 2.28 GB | 6.75 GB |
| Phase B with packed sites | about 24 per contact | 10 | 4 | about 38 B | 1.61 GB | 4.75 GB |

- Drosophila has no compact myelin, so `per_segment` adds nothing for either fly. A
  myelinating taxon adds 4 B per synapse while myelination acts.
- Segments are extra and depend on the import. On grown NAO they cost about 380 B per synapse
  (2.9 axon and 1.5 dendrite segments per synapse at 72 B, plus slack). An imported skeleton
  has as many segments as the source morphology has samples, not as synapses. Narrowing the
  segment record to 48 B (see "Segments") is the next lever after Phase B.

## Progress and plan changes

18 Dec 2026, branch `feat/morphology-slimming`:

- [x] Probe: `runner_equivalence` reports memory per synapse, the site census, and route
  delays (`--dump-delays`).
- [x] A1: myelin per axon segment, `MyelinModel`, migration with an error report, run-time
  switching.
- [x] A2: 48 B `Synapse`, no `weight`/`p_release`/`delay_ms`, `bent` flag, `u8`/`u32` fields,
  `RouteSteps` (`u16`), `syn_den_steps` removed, lossless `site_codec`.
- [x] Versioned snapshot (`morph_format = 1`) and the format-0 fixture from the base build.
- [x] Measurements and parity (above).
- [x] Rebased onto b1126f17 (#166 SONATA) and 79beaf17 (#177); SONATA placement test.
- [x] Import-time morphology on a complete fly: uniqueness index, point-only reconstruction
  grids, the onset fix, and the BANC and NAO Core measurements (above). BANC does not reach
  its first step with the uniqueness pass on; 19 Dec: a connectome skips it unless its file
  names it, and BANC reaches its first step in 84 s (see the decision under the options).
- [ ] Contacts on real neurites (BANC synapse coordinates or skeletons): a follow-up; the data
  fetch is the user's decision.
- [x] 19 Dec: a layer move keeps the plasticity-modified weight (test); an import builds its
  morphology once (hash-checked); the route index took 13 MB instead of 491 MB on NAO Core (this branch's router, since replaced by #173's, which takes 12 MB);
  the automatic point-only budget stays 50,000; a requested reconstruction follows the
  memory headroom, up to 1.25 M connections (measured on the male CNS), and is recorded in
  the snapshot.
- [x] 19 Dec: rebased onto d068d34b (#179, #180), then 3e63242b (#181) and edc4014c (#183);
  `per_synapse_legacy` parity against d068d34b and 3e63242b on NAO and the default network
  (above).
- [x] 19 Dec: merged main 403713ef (#173). #173's router replaces this branch's; both were
  measured first (see "Merged with #173"). Parity against 403713ef: the same digests as
  against 3e63242b in every row.
- [ ] A faster broad phase inside #173's router (this branch's was 1.6 to 3 times faster on
  NAO Core and the zebrafish): a follow-up.
- [ ] Phase B: waits for `feat/sparse-recurrent-weights`.
- [ ] Segment slimming (72 B to 48 B): a follow-up.
- [x] 19 Dec, branch `fix/per-network-evolve-state` (local; waits for the user's approval):
  `Morphology::evolve`'s call count and tuning are per network and saved in the runtime
  state (see "Follow-up: per-network evolve state").

### Changes from the brief

- `weight` could not be dropped without a behaviour change: its one simulation reader
  restored stale creation weights on a layer move (see "Weight"). The move now keeps live
  weights, as decided on 19 Dec (the old behaviour was a bug), and
  `a_layer_move_keeps_the_learned_weight` checks it.
- Sites stay `Point3` in RAM (see "Sites"). The codec exists and is tested, and is used for
  the census only.
- The stored bend point is gone. It was never drawn, so the picture is unchanged.
- `syn_den_steps` was always 0, because the dendritic time is folded into the one route count.
  The array was removed rather than narrowed.
- The dendritic bAP delay test now uses a route of 18 steps (12 + 6), which is what route
  quantisation produced in production. The separate dendritic delay it tested was dead code.
- Use of morphology now caps the hidden layer count at 254 (`MAX_HIDDEN_LAYERS`), because of the
  `u8` layer field. The shipped profiles use at most 10.

### Known differences under `per_segment`

These are intended model changes, not regressions. `per_synapse_legacy` reproduces the base
exactly.

- The activity that drives adaptive myelination is the presynaptic trace, not the
  pre × post product.
- Latency and the dendritic time are not myelinated, the axon initial segment stays bare, and
  a bouton with no axon segment stays unmyelinated. A legacy file therefore cannot always
  migrate exactly (see "Myelin migration error").

### Tests

All runs used `CARGO_TARGET_DIR=<worktree>/target NM_DISABLE_OPENCL=1` through `cargo-slot`,
on the branch rebased onto 79beaf17.

| Command | Result |
|---|---|
| `cargo test --locked --all-features --lib --bin web_ui -- --test-threads=4` | lib: 1253 passed, 1 failed, 5 ignored. The failure was the libm scan of the model path: the index called std `acos` and `powi`. Fixed in "the uniqueness index uses libm" and rerun (below). `web_ui` (`--bin web_ui`, run separately after the fix): 71 passed |
| `cargo test --locked --all-features --lib -- libm_model_path uniqueness_ synapse_grids_cover anatomy_parallel point_only segment_cells` (after the fix) | 13 passed |
| `cargo test --locked --all-features --lib -- uniqueness_ synapse_grids_cover anatomy_parallel point_only morphology_slimming_tests myelin_model_tests axon_path sonata::` | 39 passed, 1 ignored (the `axon_path` release experiment) |
| `cargo test --locked -p aarnn-sonata` | 26 passed |
| `cargo test --locked --all-features --test phase0_baseline` | passed |
| `UCX_VFS_ENABLE=n cargo test --locked --all-features --test '*' --no-fail-fast` | 33 binaries, 200 passed. Without `UCX_VFS_ENABLE=n`, the 4 `placement_cli` tests fail on this laptop: UCX (linked through `libmpi`) prints an inotify-limit error to stdout, before the CLI's JSON. That is environmental, and unrelated to this branch |
| `cargo clippy --all-features --lib --bins` | exit 0. Two warnings in the new code were fixed; the rest predate this branch |
