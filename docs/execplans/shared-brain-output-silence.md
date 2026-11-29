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
- [~] `2026-11-29 07:30Z` Milestone 4: before/after probe runs on qc02
  (Slurm jobs 4688-4691, 10 000 adaptation steps then 5 x 1000 probe steps,
  depth 6 and depth 1, `MemoryMax=2G` scopes); crate tests on qc04 (job
  4693, `MemoryMax=8G`).

## Validation and acceptance

Acceptance on a copy of the production snapshot, with the probe:

- outputs fire at a sensible rate (a few Hz to tens of Hz) under driven
  input;
- different input patterns give different output rate vectors;
- hidden-layer rates stay bounded (no runaway) over the run.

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

To be completed.
