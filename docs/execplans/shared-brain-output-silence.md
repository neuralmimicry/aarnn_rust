# Restore output firing in the shared AARNN brain

This ExecPlan is a living document maintained under `.agent/PLANS.md`.

## Purpose and observable outcome

The production shared brain `neuralmimicry-shared-snn` (brain id
`neuralmimicry-shared`) produces no output spikes. Gail's AARNN mirror has
reported `candidate_source="network_output_unavailable"` for every response
since 28 Nov 2026 11:20 UTC, and robots and the WebGL simulator receive no
motor drive. The hidden layer nearest the sensory input does spike.

The outcome of this plan is:

1. an offline reproduction of the silence on a read-only copy of the
   production snapshot;
2. an evidence-backed account of the mechanism, with file and line
   references, and of when it started;
3. a principled fix on branch `fix/shared-brain-output-silence`, with
   tests, shown offline on a copy of the snapshot to make the outputs fire
   at a sensible rate, to keep them responsive to the input and to leave the
   hidden layers stable.

Applying the fix to production is out of scope and is a decision for the
user.

## Specification authority and traceability

- Biological semantics: `docs/specifications/distributed-whole-brain-emulator-v1.1.md`
  (neuron, synapse and plasticity model). The change touches plasticity and
  homeostasis only; it does not touch logical time, ordering, transport or
  persistence ordering.
- `INV-014` (single authoritative owner of every weight and plasticity
  trace): the new homeostatic state lives beside the existing
  `RateHomeostat` in the runner that owns the rows, so ownership is
  unchanged.
- `INV-008` (replay independent of scheduling): the change is a
  deterministic per-row computation in the existing serial step order.
- Project principles (user directives): plasticity changes only existing
  synapses and has a homeostat; AARNN learns by experience, not by weight
  fitting; no one-off weight hacks.

## Prerequisites and phase boundary

None beyond `origin/main` at `b40bc2a`. The topology-drift fix
(aarnn_rust PR #49, `fix/sharded-growth-topology-drift`) is independent and
is not required for the offline reproduction.

## Scope

- `src/aarnn/plasticity.rs`: synaptic scaling and the rate homeostat.
- `src/runner.rs`: where scaling and homeostasis are applied each step.
- `examples/output_silence_probe.rs`: offline probe.
- Tests in `src/aarnn/plasticity.rs` and `src/runner.rs`.

## Non-goals

- Changing the production brain, its snapshots or running workers.
- The topology-drift bug (PR #49).
- Re-tuning neuron presets, connectome imports or growth.

## Repository orientation

- Worktree: `scratchpad/aarnn-output-silence`, branch
  `fix/shared-brain-output-silence` from `origin/main` `b40bc2a`.
- Build used for the probe:
  `CARGO_BUILD_JOBS=6 CARGO_TARGET_DIR=<repo>/target/output-silence cargo build --release --no-default-features --features parallel,growth3d,morpho --example output_silence_probe`.
  Production containers use `engine_runtime`
  (`parallel,sysinfo,opencl,obs,shmem,growth3d,morpho`); the probe omits
  the device, observability and shared-memory features, which do not change
  the CPU reference semantics.
- Production snapshot: PVC `aarnn-web-ui-data` (NFS from qc01,
  `/home/continuum-shared-storage/aarnn-aarnn-web-ui-data-pvc-8ce8b2f4-…/runtime/users/system/workspaces/neuralmimicry-shared-snn/latest.snapshot.json`).
  Read-only copy: qc01 `/home/srv-archive/aarnn-analysis/output-silence-20261128/`.
  Six-hourly history: qc01 `/srv/aarnn-offline-backups` (29 Oct onwards) and
  `baseline.snapshot.json` (22 Sep).

## Architecture and safety constraints

- No new synapses: scaling multiplies existing weights only; absent
  synapses stay absent and signs never change.
- The homeostat remains the only mechanism that changes a cell's total
  synaptic strength; Hebbian learning redistributes within it.
- New persisted state must deserialise from older snapshots (serde
  default) and be harmless when absent.

## Milestones

1. Offline reproduction of the silence on the snapshot copy.
2. Mechanism identified with evidence and history.
3. Fix implemented with unit tests.
4. Offline before/after comparison on the snapshot copy.
5. Branch pushed (no PR, CI congested).

## Progress

- [x] `2026-11-28 23:32Z` Snapshot and manifest copied read-only to qc01
  `/home/srv-archive/aarnn-analysis/output-silence-20261128/`.
- [x] `2026-11-28 23:45Z` Snapshot history summarised for 31 snapshots
  (`history.jsonl` in the same directory).
- [x] `2026-11-29 00:20Z` Milestone 1: silence reproduced offline with
  `examples/output_silence_probe.rs` on the snapshot copy (pristine
  `b40bc2a` build, depth 6, 1000 steps per pattern, 20 Hz input): output
  0 Hz for every pattern, output current 0, source layer (layer 1, 1916
  cells) at 0.00-0.01 Hz with mean current 0.10-0.13 against an Izhikevich
  rheobase of about 4, layer 0 at 56-59 Hz.
- [x] `2026-11-29 01:00Z` Milestone 2: mechanism identified (see
  Surprises & Discoveries).
- [x] `2026-11-29 07:20Z` Milestone 3: homeostatic synaptic budget and
  output set-point floor implemented; 16 plasticity tests pass (standalone
  harness compiling `src/aarnn/plasticity.rs` with ndarray and serde).
- [x] `2026-11-29 08:20Z` Crate lib tests on qc04 (aarch64, debug,
  `--no-default-features --features parallel,growth3d,morpho`): 563 passed,
  1 ignored, 0 failed (budget commit); `--features parallel` only: 443
  passed. The default feature set needs fontconfig, which the qc nodes
  lack, so it was not run there.
- [x] `2026-11-29 12:30Z` Milestone 4 complete; results in the
  Validation section. Growth-preserving set points added after `d1_after`
  and `d1_after_long` showed growth suspending the homeostat (D4).
- [x] `2026-11-29 08:50Z` Lib tests on the final code (qc04, run `t8`):
  563 passed, 1 ignored, 0 failed.
- [x] `2026-11-29 07:30Z` Milestone 4 runs started: before/after probe runs on qc02
  (Slurm jobs 4688-4691, 10 000 adaptation steps then 5 x 1000 probe steps,
  depth 6 and depth 1, `MemoryMax=2G` scopes); crate tests on qc04 (job
  4693, `MemoryMax=8G`).

## Validation and acceptance

### Offline results (copy of the 28 Nov 23:30 snapshot)

Protocol: `output_silence_probe --adapt-steps N` runs N steps of mixed
input (uniform, low half, silence, high half, two sparse quarters; 250 ms
each; 20-80 Hz per driven channel), then runs each probe pattern for 1000
steps from the adapted state. Runs on qc02/qc04 (aarch64) under Slurm with
`MemoryMax=2G`; results in qc02/qc04 `~/osil-run/runs/` and copied to the
scratchpad `osil/res/`.

| Run | Code | Depth | Adapt | Output Hz (silence / uniform / low / high / sparse) | Layer-1 Hz | `w_out` row sum |
|---|---|---|---|---|---|---|
| `e0_before` | `b40bc2a` | 6 | 0 | 0 / 0 / 0 / 0 / 0 | 0.00-0.01 | 1.056 |
| `d1_before` | `b40bc2a` | 1 | 10 s | 0 / 0 / 0 / 0 / 0 | 0.00 | 1.06 |
| `d6_after` | budget only | 6 | 10 s | 0 / 2.12 / 1.12 / 0.56 / 1.19 | 0.26-0.87 | 76-119 |
| `d1_after` | budget only | 1 | 10 s | 0 / 0 / 0.06 / 0 / 0 | 0.12-0.21 | 126-141 |
| `d1_after_long` | budget only | 1 | 30 s | 0 / 0 / 0 / 0 / 0 | 0.18-0.21 | 217 (saturated) |
| `d6_after2` | budget + growth set points | 6 | 10 s | 0.69 / 1.25 / 1.06 / 0.50 / 1.88 | 0.59-0.90 | 71-89 |
| `d1_after2` | budget + growth set points | 1 | 20 s | 0.31 / 0.50 / 0.50 / 0.44 / 0.12 | 0.58-0.69 | 63-83 |
| `d1_after2_floor5` | as above, output floor 5 Hz | 1 | 20 s | 3.81 / 1.75 / 4.31 / 4.06 / 3.94 | 0.96-1.71 | 156-176 |

Trial-to-trial noise (`--trials 3`, final code, depth 1, 15 s adaptation;
mean output Hz per pattern, then mean L1 distance between trials of one
pattern and between the trial means of two patterns):

| Run | silence / uniform / low / high / sparse | Within-pattern L1 | Between-pattern L1 |
|---|---|---|---|
| `t_d1_floor0` | 0.08 / 0.04 / 0.25 / 0.29 / 0.12 | 0.7-5.3 Hz | 1.3-4.0 Hz |
| `t_d1_floor5` | 1.73 / 1.23 / 1.17 / 0.88 / 1.35 | 5.3-14.0 Hz | 5.3-8.3 Hz |

At depth 1 the between-pattern differences are no larger than the
trial-to-trial noise, and silence drives the outputs as much as input does:
the outputs fire, but their input dependence is not demonstrated there. At
depth 6 the single-trial differences are larger (`d6_after`: 0 Hz under
silence against 2.1 Hz under uniform input, 16 of 16 outputs active).

Layer 0 stays at 57-62 Hz (depth 6) and 75-86 Hz (depth 1) in every run,
with and without the fix: no hidden-layer runaway. Layer 1 converges on its
1 Hz set point after one overshoot (8 Hz at 4.5 s).

### Acceptance

- [x] Outputs fire after the fix (0.1-1.9 Hz at the default 1 Hz set point,
  1-4 Hz with a 5 Hz floor); never before it.
- [~] Different inputs give different outputs: shown at depth 6, not
  distinguishable from noise at depth 1 (see above and Outcomes).
- [x] Hidden-layer rates stay bounded; no runaway in any run.

## Rollout, compatibility and rollback

- Persistence: `RateHomeostat` gains `budget` (serde default, empty =
  every budget 1). Older snapshots load unchanged; newer snapshots loaded by
  an older binary ignore the field (unknown fields are not denied) and fall
  back to fixed-target scaling. No migration and no point of no return.
- Configuration: `aarnn_homeostatic_scaling_budget` (default `true`) and
  `aarnn_output_min_rate_hz` (default `0`) are new `NetworkConfig` fields
  with defaults, so existing network JSON and snapshots need no change.
- Behaviour change for every AARNN network with
  `aarnn_synaptic_scaling_strength > 0` and plasticity enabled: cells below
  their rate set point can now raise their summed input above the scaling
  target, and growth no longer suspends the homeostat. Networks with
  plasticity off are unchanged (budgets stay 1).
- Rollback: set `aarnn_homeostatic_scaling_budget=false` in the network
  config (restores fixed-target scaling; budgets are kept but unused), or
  redeploy the previous image. The set-point change in `RateHomeostat::fit`
  has no switch; rolling it back needs the previous image.
- Recommended production rollout (user decision, not done here): ship in a
  release after PR #49; before restart copy `latest.snapshot.json` and
  `manifest.json` aside; restart the orchestrator and workers; watch the
  output rate, layer rates and `runtime_state.rate_homeostat.budget` in the
  canonical snapshot for 10-30 minutes of biological time; then check
  Gail's mirror `candidate_source` moving from
  `network_output_unavailable` to `network_output_decoder` or
  `network_output_unmapped`.

## Risks and mitigations

- Homeostatic overshoot (layer 1 to 8 Hz, outputs to 5 Hz before settling)
  - bounded by the per-synapse `w_max`, the budget bounds and the
  homeostat's own down-scaling; watch for sustained bursts after rollout.
- Distributed snapshots: the budget travels with `rate_homeostat` in the
  runner snapshot. If the orchestrator's canonical snapshot does not carry
  workers' homeostat state, budgets restart at 1 after each restart and
  must be rebuilt (seconds of biological time). Verify after rollout.
- Middle-of-layer removal shifts later budgets by one index (D2).

## Surprises & Discoveries

Evidence: canonical snapshot `t_ms=7 723 250`, hidden layers 137 and 1916
cells, 32 sensory, 16 output, `use_morphology=false`, `clumping_design=
HumanBrain`. `get_io_layers` (runner.rs, `AarnnBiomimicryProfile::Human`
arm) maps both the sensory input and the output readout to hidden layer 1
for a two-layer brain, so the output reads the 1916-cell layer.

1. **Fixed-target row-sum scaling pins every cell's summed input at about
   1.0.** `Runner::apply_synaptic_scaling` (runner.rs, called every step for
   AARNN after `apply_rate_homeostasis`) applies
   `plasticity::apply_synaptic_scaling_matrix_rows` to every row of `w_in`,
   `w_hh_fwd`, `w_hh_bwd`, `w_hh_rec` and `w_out`, moving each row 2 % per
   step (`aarnn_synaptic_scaling_strength=0.02`) toward a summed magnitude of
   `aarnn_synaptic_scaling_target=1.0` (Human profile defaults in
   `config.rs`). It runs whether or not plasticity is enabled. In the
   snapshot every non-empty row of every matrix sums to 0.95-1.06.
   With the AMPA/NMDA filter one unit of weight delivers about 10
   step-currents of charge, so a cell receiving `f` presynaptic spikes per
   step per unit row sum gets about `10 f`. The RS/IB/CH/FS Izhikevich
   rheobase (b = 0.2) is 4, so a cell can fire only if about 40 % of its
   presynaptic weight fires every millisecond. Layer 0 fires at ~57 Hz
   (6 % per step): layer-1 cells receive 0.10-0.13 on average and at most
   2.8, and never fire; only 143 of 1916 have any sensory synapse at all.
   With a silent source layer the output current is exactly zero.
2. **The rate homeostat detects the deficit but is cancelled.** The
   homeostat added on 23 Nov (`apply_rate_homeostasis`,
   `plasticity::homeostatic_scale_rows`) gives silent cells their 1 Hz floor
   set point (`MIN_SET_POINT_HZ`), error +1, and scales their rows by
   `exp(0.01)` every 10 ms. Row-sum scaling removes 2 % of the excess every
   step, 20 times as fast. The equilibrium row sum is 1.056; the snapshot's
   `w_out` rows sit at 1.0564 and the miniature in
   `homeostat_and_row_sum_scaling_no_longer_cancel` reproduces 1.0564.
3. **Intrinsic excitability cannot compensate.** The output and layer-1
   threshold offsets sit at exactly -0.15038: for a silent cell the offset
   integrates `-homeostasis_gain * target_rate * dt` (0.25 x 3 Hz x 1 ms)
   but decays with the 200 ms adaptive-threshold time constant, so it
   settles at -0.25 x 0.003 / (1 - e^-1/200) = -0.150, far from the
   configured floor of -2 and from the rheobase of 4.
4. **The gain floor is a no-op for this brain.** The output gain floor in
   `Runner::step` returns `None` for `AarnnBiomimicryProfile::Human` and is
   gated on spikes in the source layer, which is silent, so
   `aarnn_output_gain_floor_enabled=true` cannot help.
5. **Neuromodulation is not the cause.** Dopamine, serotonin,
   noradrenaline and acetylcholine stay at their baselines of 1.0 and the
   mean release factor is 1.0 in every probe pattern.
6. **History.** `baseline.snapshot.json` (22 Sep, `t_ms` 2 499 250) had
   `w_out` rows summing to 16.7 but already a silent layer 1 and outputs.
   From the first six-hourly backup (29 Oct, `t_ms` 5 508 750) to 28 Nov
   00:00 the rows sum to exactly 1.000; the brain did not advance between
   13 Nov and 28 Nov 00:00. From 28 Nov 06:00 (the release carrying the
   23 Nov homeostat) they sit at 1.056. Plasticity therefore did not train
   `w_out` down gradually: weight maintenance normalised it to the fixed
   target, and layer 1 has been silent in every snapshot since 22 Sep. The
   one usable response from a freshly booted network at 22:51:55 fits a
   new network whose initial weights had not yet been normalised.
7. **Growth suspended the homeostat.** `RateHomeostat::fit` restarted a
   population's 2 s warm-up whenever its size changed. Offline, growth adds
   about 15 cells per second to layer 0 and, once layer 1 starts firing, a
   few cells per second to layer 1, so with the budget alone (first fix
   commit) layer 1's budget froze at 18.8 from 7 s onwards while every
   resize restarted its warm-up, and the outputs stayed below 0.1 Hz at
   10 s (`d1_after`). A homeostat that cannot act in a growing layer
   conflicts with growth being on by default, so set points now survive
   growth (D4).
8. **Homeostatic overshoot.** With the budget, layer 1 overshot to 8 Hz
   and the outputs to 4.8 Hz at 4.5 s before the homeostat pulled them back
   (`d1_after` trace): integral control acting every 10 ms with a 1 s rate
   average. This is the configured homeostat's own dynamics, previously
   hidden because row-sum scaling held every row fixed.

## Decision Log

- `2026-11-29 D1` Fix the conflict between row-sum scaling and the rate
  homeostat rather than add an output-only gain. Each cell gets a
  homeostatic synaptic budget (`RateHomeostat::budget`): row-sum scaling
  holds each of the cell's rows at `target x budget`, and the homeostat
  moves the budget by the change in total input strength it actually
  achieved. Hebbian learning still competes within the budget; only the
  homeostat changes the total (Turrigiano 2008 division of labour).
  Alternatives rejected: (a) a larger output gain floor or import-time
  `w_out` rescale - a one-off that leaves layer 1 silent and is undone by
  the next normalisation; (b) disabling row-sum scaling - removes the
  competitive constraint on Hebbian learning; (c) skipping normalisation
  only for under-active cells - oscillates, because normalisation pulls the
  row back to 1.0 as soon as the cell reaches its set point; (d) deeper
  intrinsic-threshold authority - makes outputs fire tonically regardless
  of input. Scaling multiplies existing synapses only, keeps signs, honours
  `w_max` and creates nothing. Kill switch:
  `aarnn_homeostatic_scaling_budget=false` restores the old behaviour.
- `2026-11-29 D2` Budgets survive population resizes (growth, migration,
  layer splits): existing cells keep theirs by index and newcomers take the
  population median. Resetting them like set points would re-silence a
  growing layer. Removal in the middle of a layer shifts later budgets by
  one index; cells in one layer have similar budgets, so the error is small.
- `2026-11-29 D4` Growth (an append-only resize with an unchanged number
  of populations) keeps existing cells' rates and set points; newcomers
  take the population median. Shrinking and a change in the number of
  populations still restart the warm-up, because removal from the middle
  of a layer shifts indices. The existing unit test that asserted a restart
  on growth now asserts the new rule.
- `2026-11-29 D3` Add `aarnn_output_min_rate_hz` (default 0 = unchanged)
  so an operator can make the motor population defend a minimum rate. It is
  applied as a floor on the output set points in the rate error.

## Outcomes & Retrospective

- The silence is a weight-maintenance conflict, not a decoder, ownership,
  neuromodulation or gain-floor fault: fixed-target row-sum scaling held
  every cell's summed input at ~1, too little for the readout layer to fire,
  and it cancelled the rate homeostat; growth then kept restarting the
  homeostat's warm-up. Neither training nor plasticity drove `w_out` down
  gradually.
- With the homeostatic budget and growth-preserving set points the outputs
  fire offline at 0.1-1.9 Hz with the default 1 Hz set point and 1-4 Hz
  with `aarnn_output_min_rate_hz=5`, the readout layer settles near 1 Hz and
  layer 0 is unchanged. Input dependence is visible at depth 6 but at
  depth 1 (the depth production auto-tunes to) it is within trial noise.
- Input responsiveness at the output is limited by the brain's structure:
  only 143 of the 1916 readout-layer cells have any sensory synapse and
  layer 0, which provides most of their drive, has no sensory input, so the
  outputs also fire spontaneously under silence. Strengthening sensory
  wiring is a growth/topology question outside this plan.
- Remaining follow-ups: sensory synapse formation into the readout layer;
  the 0.150 ceiling on intrinsic (threshold) homeostasis for silent cells;
  the homeostat's 1 s overshoot; whether distributed canonical snapshots
  carry workers' homeostat state.

## Addendum 2026-12-01: still silent after the rollout (distributed execution)

After release `0851519` (with the budget fix) went live on 1 Dec about
16:00 UTC, `/api/activity` for `neuralmimicry-shared-snn` still showed no
output spikes. The cause is not homeostasis: the API was not reading the
shared brain at all.

### Evidence (1 Dec, read-only)

- `/api/activity` answered from `http://192.168.1.63:50051` (native-qc03)
  with three hidden layers and `output_source_layer=3`; the restored brain
  has two hidden layers (256 and 2745 cells) and its output stage at
  index 2. `sim_step` was 590 533 at 20:3x and 626 698 at 21:12, that is,
  counted from qc03's process start at 15:59:28 at about 33 steps/s; the
  snapshot is at `t_ms` 8 140 800.
- Each native worker runs `aarnn_rust --node --brain-id
  neuralmimicry-shared-snn --config /usr/share/aarnn-rust/config.json`. That
  file is a 3 x 70-cell network with 0 sensory and 0 output neurons. At
  start the worker preloads it under the shared brain's id, gives it every
  layer (`assigned_layers = 0..=num_hidden_layers`, `src/main.rs` node
  preload) and starts stepping it ("Started independent simulation worker
  for network neuralmimicry-shared-snn"). On qc03 it then grew from 215
  interneurons, 5 sensory and 5 motor at 15:59:51 to 1594/46/133 at
  20:14, adding output neurons by the I/O-ratio policy ("AARNN output node
  formed: 138/138" at 20:34).
- The deb upgrade restarted the workers between 15:57:41 and 16:02:16.
  After that, qc00, qc03, qc04, sm00 and sm01 never completed a Join:
  1667-1689 attempts each, every ~10 s, all "join: ... Timeout expired",
  continuing past 20:40. They never heartbeated, so they never received the
  LoadNetwork that carries the snapshot ("Updating network ... [config
  changed]" appears only in their pre-restart logs). Only qc02 joined
  (15:58:45) and got a warm copy of layer 1.
- `Join` awaited a full placement pass (`self.rebalance_networks().await`)
  before replying. The orchestrator holds the 404 MB snapshot
  (`NM_DISTRIBUTE_STARTUP_SNAPSHOT=1`), and a pass decodes its metadata and
  hashes and copies the payload per node. Offline, with this snapshot
  (`examples/join_latency_probe.rs`, x86 laptop), six joins took
  10.5-14.2 s each against the worker's 8 s RPC timeout and one periodic
  pass took 7.7 s. The orchestrator dashboard still listed the five
  workers, because Join registers the node before the pass.
- `/api/activity` (and the Gail mirror's `output_owner_activity`) takes
  the first worker reporting `output_stage_assigned`. Every unplaced
  worker reported true for its own startup network, so the API served
  qc03's 5-hour-old startup network, whose readout layer is silent.
- The canonical `latest.snapshot.json` is written by the web UI's local
  workspace runtime (`--runtime-root`, `NM_RUNTIME_RESUME_EXISTING_WORKSPACES=1`;
  its log grows `total_neurons` 2955 to 3053, matching the snapshot's
  3049), not by the cluster. It carries `rate_homeostat` with budgets
  (readout layer 2.2/27/107 min/median/max, outputs 34/63/97, equal to the
  `w_out` row sums) and an output rate of 0.32-1.04 Hz per cell
  (`rate_ema_o` mean 0.73 Hz): the budget fix works in that unsliced
  runner. Snapshot config: `aarnn_homeostatic_scaling_budget=true`,
  `aarnn_synaptic_scaling_strength=0.02`, `aarnn_synaptic_scaling_target=1`,
  `aarnn_rate_homeostasis_gain=1`, `aarnn_rate_homeostasis_target_hz=0`,
  `aarnn_output_min_rate_hz=0`, `aarnn_layer_depth=6` (workers auto-tune
  to 1), `growth_enabled=true`. Nothing overrides the homeostasis defaults.

### Second cause: shards drop each other's layers after growth

Running the restored brain offline under the production layer split
showed a second, independent cause. A shard grows only the layers it
owns, so after the owner's first growth event its copy of a layer is
wider than the other shards' copies, and `admit_staged_remote_layer`
dropped every frame whose width differed. In the split below the layer-0
owner grew layer 0 from 256 to 258 cells 0.5 s after the restore (and to
295 by 2.5 s); from then on the readout shard received no layer-0 spikes.
In 100 ms windows its readout layer went 30.6, 5.6, 2.8, 1.3, 0.6 Hz
(homeostatic settling after the restore burst), then, once layer 0
diverged, 0.15, 0.03, 0.01 Hz, and the outputs stayed silent
(`split_sizes` diagnostic run).

### Fix (branch `fix/distributed-output-homeostat`)

1. `join` schedules the placement pass (`schedule_rebalance`, as heartbeats
   already do) instead of awaiting it, and replies without taking the state
   lock again. The node is registered before the reply; its LoadNetwork is
   queued by that pass, or by the periodic pass if another pass holds the
   gate, and arrives with the next heartbeat.
2. A worker's preload is registered as provisional
   (`NodeState::insert_provisional_network`); `GetNetworkActivity` reports
   no sensory or output stage for it until a LoadNetwork for the network
   has been applied. The API then fails visibly ("no available active
   worker owns output-source layer") instead of serving a startup network
   as the shared brain.
3. `admit_staged_remote_layer` (and the remote output-stage admission)
   admits the cells both copies have: growth appends newborns at the end
   of a layer, so the frame's common prefix is the same cells on both
   shards. The owner's newborns stay invisible to other shards, whose
   layers have no synapses from them anyway. Removal in the middle of a
   layer on its owner shifts later cells by one until the next load; the
   warm-copy path already accepted that.

No change to homeostasis, the snapshot format or configuration.

### Offline results

Join latency (`examples/join_latency_probe.rs`, copy of the 1 Dec 20:26
snapshot, x86 laptop, six workers joining in turn, each reporting a
preloaded network with load fingerprint 0):

| Code | Join latency per worker | LoadNetwork queued |
|---|---|---|
| `884dfcf` (before) | 10.5 / 12.5 / 12.0 / 12.8 / 14.2 / 13.3 s | 6 |
| this branch | 0.00 s for all six | 6 |

Decoding the held snapshot's metadata alone took 4.6 s and one periodic
pass 7.7 s; every pass holds the orchestrator's state write lock while it
decodes, hashes and copies the 404 MB payload. A Join (or heartbeat) that
arrives during a pass still waits for that pass's lock; production
heartbeats every 5 s from qc02 have not timed out since 15:58, so passes
there stay under 8 s, but the margin is small (see Remaining risks).

Restored shared brain under the production split
(`examples/shard_output_probe.rs --split 1 --depth 1`: shard A owns layer
0, shard B the readout layer 1 and the output stage, staged boundary
exchange as in `distributed.rs`, depth 1 as the workers auto-tune;
20 Hz Bernoulli input on all 32 sensory channels unless stated; each
segment continues from the previous one). One step costs 0.3-0.5 s per
shard here and on qc03 before the restart, so these runs cover seconds of
biological time.

With all three fixes (`split_prefix` run, 0.5 s segments; layer-0 size on
its owner / on the readout shard in the last column):

| t (s) | Input | Output spikes | Layer 0 Hz | Layer 1 Hz | Readout / output budget median | Layer 0 cells |
|---|---|---|---|---|---|---|
| restored | - | - | - | - | 27.5 / 62.9 | 256 / 256 |
| 0.0-0.5 | uniform | 53 (6.6 Hz/cell, 16/16) | 83.1 | 8.17 | 19.9 / 39.9 | 256 / 256 |
| 0.5-1.0 | uniform | 0 | 82.0 | 0.31 | 16.8 / 30.2 | 265 / 256 |
| 1.0-1.5 | uniform | 0 | 83.9 | 0.50 | 17.4 / 27.4 | 275 / 256 |
| 1.5-2.0 | uniform | 0 | 87.7 | 0.92 | 19.1 / 31.4 | 285 / 256 |
| 2.0-2.5 | uniform | 0 | 92.2 | 1.24 | 20.7 / 39.2 | 295 / 256 |
| 2.5-3.0 | uniform | 0 | 94.7 | 1.04 | 22.5 / 54.4 | 304 / 256 |
| 3.0-3.5 | silence | 2 (0.25 Hz/cell, 2/16) | 98.2 | 0.96 | 24.4 / 81.0 | 314 / 256 |
| 3.5-4.0 | silence | 38 (4.75 Hz/cell, 16/16) | 99.2 | 2.14 | 23.9 / 86.8 | 324 / 256 |
| 4.0-4.5 | uniform | 24 (3.0 Hz/cell, 16/16) | 104.3 | 2.56 | 19.2 / 57.5 | 334 / 256 |
| 4.5-5.0 | uniform | 0 | 106.9 | 0.53 | 18.1 / 41.6 | 344 / 256 |
| 5.0-5.5 | high half 40 Hz | 5 (0.63 Hz/cell, 5/16) | 109.2 | 1.35 | 19.0 / 38.6 | 354 / 256 |
| 5.5-6.0 | low half 40 Hz | 0 | 113.1 | 0.84 | 19.6 / 43.3 | 364 / 256 |

The first 100 ms after the restore is a burst (readout layer 30 Hz, all
53 output spikes of the first segment), the depth-6 brain meeting depth 1.
The homeostat then pulls the readout layer down. With the admission fix
it settles at its 1 Hz set point (0.3 to 1.2 Hz by 2 s), where without
it the readout layer was cut off at 0.5 s and decayed to 0.01 Hz. The
output budgets then climb until the outputs fire again at 3.0 s: 69
spikes in 3.0-6.0 s (1.4 Hz per cell; 122 in all 6 s), every output
active, in bursts that the integral controller overshoots and pulls back (4.75 Hz, then
0). Under these homeostatic transients the outputs fire with and without
input, so input dependence is not shown here. Layer 1 stays between 0.3
and 2.6 Hz. Layer 0 rises from 82 to 113 Hz while its owner grows it by
about 20 cells per second (256 to 364). The rise is not caused by this
change (run A, without the admission fix: 82, 86, 93 Hz over 3 s); it is
bounded over these 6 s but still rising, so watch it after rollout.

Regression tests: `join_response_does_not_wait_for_an_active_rebalance`,
`preloaded_network_owns_no_stage_until_the_orchestrator_places_it`
(`src/distributed.rs`) and `remote_layer_frames_survive_growth_on_their_owner`
(`src/runner.rs`) fail with their fix reverted and pass with it;
`join_schedules_the_load_for_a_restarted_worker` guards that the deferred
pass still queues a restarted worker's LoadNetwork. The stable-migration
integration tests run the join-scheduled pass before clearing the legacy
projection. Locally: 109 `distributed::`, `layer_shard::` and shard runner
tests and the 5 `live_migration_registration` tests pass (`--features
parallel,growth3d,morpho,stable_executor_live`); `cargo check --locked
--all-features --lib --bins --tests` is clean.

### Rollout

Nothing to migrate and no configuration to change. Leave
`aarnn_homeostatic_scaling_budget` (default `true`) and
`aarnn_output_min_rate_hz` (default `0`) as they are; set no new
environment variable.

1. Before any restart, on qc01, copy the canonical snapshot aside (it is
   written by the web UI's runtime, which keeps autosaving during the
   rollout):
   `D=/home/continuum-shared-storage/aarnn-aarnn-web-ui-data-pvc-8ce8b2f4-*/runtime/users/system/workspaces/neuralmimicry-shared-snn;
   O=/home/srv-archive/aarnn-analysis/pre-<release>; sudo mkdir -p $O;
   sudo cp --preserve=timestamps $D/latest.snapshot.json $D/manifest.json $O/`.
2. Roll the orchestrator first (it carries the Join fix). The five workers
   stuck in their Join loop retry every ~10 s and need no restart: they
   join within seconds of the new orchestrator's start.
3. Then upgrade the worker debs. They carry the provisional preloads and
   the remote-frame admission; without the latter the outputs fall silent
   again at the first growth event. Any order works once the orchestrator
   runs the fix.
4. Within 1-3 minutes, on each worker (`journalctl -u aarnn-node`):
   "Successfully joined orchestrator", then "Updating network
   neuralmimicry-shared-snn layers to [...] [config changed]" (the
   404 MB snapshot import took 14 s on qc02); no further "Waiting for
   orchestrator ... join: ... Timeout expired". The orchestrator dashboard
   lists `drosophila_banc_0` and `tenant-aarnn` on the workers again.
5. `/api/activity`: `hidden` has 2 entries (not 3), `output_source_layer`
   is 2 (not 3), and `sim_step` is near the snapshot's 8.14 million (not
   counted from the worker's start). While a worker has not yet applied its
   load, the API answers 503 "no available active worker owns
   output-source layer ..." instead of a startup network; that is expected
   and transient.
6. Biological time is slow for this brain: the pre-restart shard owning
   the readout and output stepped at 0.3-0.7 s per step (qc03,
   `distributed/node_step`), the web UI's copy at about 1.7 steps/s.
   One second of biological time is 5-10 wall minutes, so 10-30 minutes
   of biological time is days. Watch the first 1-2 wall hours (10-20 s of
   biological time). Expect, as offline: an output burst in the first
   100 ms of biological time after the load (under a minute of wall
   time); then no outputs for about 3 s of biological time (15-30 wall
   minutes) while the homeostat brings the readout layer to its 1 Hz set
   point and raises the output budgets; then output bursts averaging about
   2 Hz per cell with every output active. `output_history` (128 steps,
   about a minute of wall time) then shows a few spikes. Layer 1 should
   stay at 0.3-3 Hz. Layer 0 rose from 82 to 113 Hz over 6 s offline
   while its owner grew it; it must level off below about 150 Hz. Gail's mirror
   `candidate_source` should move from `network_output_unavailable` to
   `network_output_decoder` or `network_output_unmapped`.
7. Warning signs: Join or heartbeat timeouts returning (a placement pass
   holding the state lock beyond 8 s), repeated "[config changed]" loads
   (reload loop), orchestrator memory growing past a few GB (each queued
   LoadNetwork holds a 404 MB copy until applied), sustained output rates
   above ~20 Hz or a hidden layer above ~150 Hz.

Rollback: redeploy the previous orchestrator image and worker deb
(`0.1.46~dev.414.0851519`). No persisted state, snapshot field or
configuration changes, so nothing else needs undoing. Rolling back
reinstates the Join timeout: workers restarted under the old orchestrator
will again serve their startup networks.

### Remaining risks and follow-ups

- Placement pass cost: 7.7 s on the laptop with this snapshot, under the
  state write lock (4.6 s metadata decode per pass, an FNV pass over
  404 MB per node, a 404 MB copy per queued LoadNetwork; heartbeats also
  FNV-hash every pending 404 MB command). Caching the decoded metadata per
  payload and hashing the payload once per pass would cut it to about 1 s.
  Not done here to keep this change small.
- Two copies of the shared brain: the web UI's local runtime steps and
  persists `latest.snapshot.json`; the cluster restores from it at
  orchestrator start and never writes back, so what the cluster learns
  from Webots and Gail is lost at every orchestrator restart, while the
  persisted copy gets none of that input.
- Unplaced preloads still step and grow (CPU, spike forwarding); they are
  now only hidden from the stage-owner queries.
- Layer 0 budgets in the snapshot sit at the homeostat's bounds (2^-10 for
  most cells, 2^10 for some): its rates are not controlled by its synaptic
  input (tonic drive, no sensory synapses), so the integral winds up.
  Harmless to the outputs; worth bounding the integral.
