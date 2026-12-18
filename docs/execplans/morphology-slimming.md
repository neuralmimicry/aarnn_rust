# ExecPlan: morphology slimming (synapse record, myelin per axon segment)

Status: Phase A implemented on branch `feat/morphology-slimming` (off `origin/main` 06bb6590),
18 Dec 2026. Phase B is a plan only; it waits for `feat/sparse-recurrent-weights`.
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

## SONATA (#166, `feat/sonata-import`, not merged): what it needs at rebase

#166 keeps the afferent/efferent placement in its lossless `CircuitStore` ("m2 (gap)") and
does not yet write `morphology::Synapse`. When it does:

- Build records with `Synapse::from(SynapseSpec { .. })`. Ids above `u32::MAX` or more than
  254 hidden layers are refused, not truncated.
- `afferent/efferent_section_id` and `section_pos`: section ids map to segment indices
  (`u32`), and `section_pos` is an f32 fraction, which is exactly what `site_codec` stores.
  Keep the SONATA values verbatim in the CircuitStore. Never re-derive them from a decoded
  site, since the codec's fraction is one that reproduces the xyz, not necessarily SONATA's.
- `afferent/efferent_segment_id` and `segment_offset` need two more `u32`/`f32` fields per
  contact if they must live in the record. Today they belong in the CircuitStore side columns.
- `afferent/efferent_center_{x,y,z}` and `surface_{x,y,z}`: center to `pre_site`/`post_site`
  (`Point3`, f32, exact if the source is f32; a f64 source loses bits and must stay in the
  CircuitStore). Surface points have no slot; keep them in the CircuitStore.
- Do not write `weight`/`p_release`/`delay_ms` onto the record. SONATA `syn_weight`, `delay`,
  `u_syn` and the rest go to the matrices or the lossless per-synapse columns.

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
- [ ] Phase B: waits for `feat/sparse-recurrent-weights`.
- [ ] Segment slimming (72 B to 48 B): a follow-up.

### Changes from the brief

- `weight` could not be dropped without a behaviour change: its one simulation reader
  restored stale creation weights on a layer move (see "Weight"). The move now keeps live
  weights. Confirm that this is wanted.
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

(See below.)
