# BANC leg-circuit extract: first real-connectome GNAT reduction

This ExecPlan is a living document maintained under `.agent/PLANS.md`.

## Purpose and observable outcome

Give the connectome explorer its first real connectome: a circuit-scale extract of the BANC v888 adult fly brain-and-nerve-cord connectome (the VNC leg circuit), converted by a Rust tool into `aarnn-explorer-sparse-v1`, imported, executed under an open-loop functional contract and reduced with the GNAT-guided search. The scientific point is the comparison with the designed 143-cell fly circuit, where the reduction removed 4 cells (−2.8 %): how much of a real wiring diagram can be removed while every motor output keeps its contract.

Observable outcomes:

- `aarnn-connectome-import extract` writes a sparse extract and a report from the BANC files, with exact u64 IDs, roles, cell types, transmitter-derived sign sources, measured positions, synapse counts, source checksums and declared dynamics.
- `aarnn-connectome-import suite` writes the explorer task suite from a contract spec that names drivers by BANC cell type.
- `aarnn-explorer import / baseline / analyse / optimise / validate` run on the extract; the counts of removed cells and synapses and the locked validation are recorded in `docs/connectome-explorer/banc-leg-extract.md`.

Research use only. Not a claim about fly behaviour.

## Specification authority and traceability

- `docs/connectome-explorer/drosophila.md` section 2 ("Real connectome data") is the required procedure; `data-formats.md` defines the sparse interchange; `methods.md` and `functional-validation.md` define GNATs, contracts and claim boundaries.
- The distributed-emulator specification (`docs/specifications/distributed-whole-brain-emulator-v1.1.md`) is not changed. The work touches no `INV-*` invariant: it is an offline import tool plus explorer runs on isolated worker copies. INV-016 (effects only from committed output) is not engaged: no actuator is driven.

## Prerequisites and phase boundary

- The explorer (`crates/aarnn-explorer`, merged in #44) is the execution and analysis path. Its legacy-runner backend is dense (about 8 bytes × H² per matrix), so the extract must stay at circuit scale.
- Another agent is changing `crates/aarnn-explorer` execution internals (a sparse backend) and `docs/connectome-explorer/drosophila.md` on another branch. This plan avoids those files except where strictly necessary (see Decision Log).

## Scope

1. A Rust converter crate `crates/aarnn-connectome-import` (Arrow IPC / feather v2 reader, BANC model, selection, sign rules, sparse writer, contract generator) with tests.
2. A configurable, recorded extract selection (`configs/connectome/banc_v888_leg_t1.toml`).
3. Import, baseline, an open-loop contract, GNAT analysis, optimisation and locked validation with the explorer.
4. If time allows, a motor-neuron to actuator body mapping for the MuJoCo fly.
5. `docs/connectome-explorer/banc-leg-extract.md`.

## Non-goals

- No whole-brain or whole-VNC execution (dense backend limit).
- No biological validation claim; no closed-loop walking in this plan.
- No change to the sparse schema; no committed BANC data (only locations and checksums).

## Repository orientation

Verified 2026-11-28 on branch `banc-leg-circuit-extract` (from `main` b40bc2a):

- Workspace root `Cargo.toml`; new member `crates/aarnn-connectome-import`. Rust 1.92.0 pinned (`rust-toolchain.toml`); clippy is not in the pinned components locally.
- Explorer: `crates/aarnn-explorer/src/model.rs::from_sparse` is the sparse importer. It rejects unknown top-level and `dataset`/`dynamics` fields but reads neuron objects loosely (extra annotation fields are ignored). Edges `output -> *` and `* -> sensory` are rejected; a `sensory -> output` edge has no native slot (compile error). Explicit `weight` overrides `count-sign-scale` per edge. Import budget: 200 000 neurons, 100 M edges (`pipeline.rs::import`).
- Execution: `exec.rs::run_with` clones the snapshot JSON (`serde_json::Value`, about 32 bytes per matrix entry) and re-imports it into `Runner` per trial; `w_hh_rec` and `p_rec` are dense H × H.
- Optimiser: `optimise.rs` screens every hidden cell with a single ablation (one full suite evaluation each), then beam search whose children are beam_width × hypotheses per round; `config.rs` accepts `optimisation.method` in {`deterministic-greedy`, `deterministic-beam`}.
- Data: `cpu-b:<archive>/connectomes/banc_v888/` (SOURCE.md, MD5SUMS.expected). Local working copies of `banc_888_meta.feather` (MD5 6275eda4…) and `banc_888_edgelist_simple_v3.feather` (MD5 08542b07…) in the session scratchpad, MD5-verified.
- Hosts: local x86_64, 16 cores, 60 GB RAM, disk 91 % full. cpu-b aarch64, 46 cores, ~46 GB free, Rust 1.92.0 via rustup, Slurm controller; cpu-a to cpu-f/gpu-a to gpu-b busy with VX-001 replicate jobs on 28 Nov.

## Architecture and safety constraints

- The converter depends only on Arrow/serde crates; the explorer round-trip test is behind the `explorer-check` feature so a plain build does not compile the runtime.
- Inputs are imposed: input neurons (descending, sensory) are the sensory role, so synapses onto them are dropped and counted (a point-neuron model cannot represent presynaptic modulation of an axon terminal).
- Motor neurons are hidden cells with one output readout each (`motor_mode = "hidden-with-readout"`), so direct descending -> motor and sensory -> motor synapses are kept. Their central output synapses are dropped (transmitter predictions for motor neurons are unreliable).
- Heavy runs use `systemd-run --user --scope -p MemoryMax=... -p MemorySwapMax=0`. Never `pkill -f` / `pgrep -f` on a pattern that appears in the same command line.

## Milestones

- M1 converter + tests: `cargo test -p aarnn-connectome-import` passes (fixture feather files with LZ4 compression; exact IDs; every selection, sign and drop rule); `--features explorer-check` round-trips through `from_sparse`.
- M2 T1 extract + report + suite: counts recorded below.
- M3 explorer import + baseline: the intact extract passes its own contract on both splits; per-trial cost and memory measured.
- M4 GNAT analysis + optimisation + locked validation; counts of removed cells and synapses.
- M5 (optional) body mapping to the 24 MuJoCo leg actuators.
- M6 docs.

## Progress

- [x] `2026-11-28 21:45Z` Discovery: AGENTS.md, PLANS.md, explorer docs and code read; data inspected with the cpu-b pyarrow venv (inspection only).
- [x] `2026-11-28 22:05Z` Converter crate builds; T1 extract in 9.7 s, 315 MB RSS: 1115 inputs (800 DN, 315 proprioceptors), 1771 hidden (1632 premotor, 139 MN), 139 readouts, 52 952 edges (975 519 synapses).
- [x] `2026-11-28 22:30Z` `cargo test -p aarnn-connectome-import`: 4 unit + 6 fixture tests pass; `cargo test --release -p aarnn-connectome-import --features explorer-check`: 7 fixture tests pass (round trip through `aarnn_explorer::model::from_sparse`, compiled weight 5 × −1 × 0.25 checked).
- [x] `2026-11-28 22:50Z` Per-trial cost measured (`examples/calibrate_scale.rs`, one 600 ms BDN2 trial, scale 0.25): explorer import + compile 4.9 s; runner import ~370 s with the default import morphology rebuild, ~3 s with `NM_REALTIME_IPC=1`; stepping 43 s (default policy) vs 24 s (`NM_REALTIME_IPC=1`), about 40 ms per 1 ms step. Output digest `11d6b413cdd08e28` and event digest `1f159126bc3e5d30` identical with `NM_REALTIME_DISABLE_MORPHO=1` and with `NM_REALTIME_IPC=1`; the default-policy digest run is pending.
- [x] `2026-11-28 23:30Z` Scale calibration (probe; 0.05-0.09 on gpu-b, Slurm job 4638; 0.1 and 0.25 locally): selective propagation at 0.05 (mean pairwise motor-pattern cosine 0.46), one shared network-wide mode from 0.06 (cosine 0.96-0.99). Scale fixed at 0.05 (D-BANC-006); a 0.08 extract is built as the runaway-regime contrast.
- [x] `2026-11-28 23:42Z` gpu-b (Slurm job 4642, 14 CPUs, controller scope MemoryMax 8 G, worker scopes 2 GiB): import (1115 / 1771 / 139, 53 091 synapses, declared-cold-start), baseline development and locked-validation both pass their own contract (one evaluation, 16 trials, 133 s), GNAT analysis (calibrated threshold, false-edge fraction 0.093): 277 hidden cells participate in GNATs (217 premotor, 60 motor), 1415 premotor cells none.
- [x] `2026-11-29 00:05Z` Runner policy equivalence (gpu-a, Slurm job 4643): all eight tasks give identical output and event digests with `NM_REALTIME_IPC=1` and with the default policy (scale 0.05, seed 1).
- [x] `2026-11-29 00:10Z` `cargo test --release -p aarnn-explorer --lib`: 35 passed, including the three `group_search_*` tests (rewritten GroupSearch with prefix and single rounds). Commits 33e9d6d (converter), 92afa65 (explorer).
- [x] `2026-11-29 00:17Z` Release explorer built on gpu-b (Slurm job 4656, Rust 1.92.0 via rustup, 6 min). Optimise launched on gpu-b (job 4660) and the 0.08 contrast on gpu-a (job 4661; import, baselines and analysis passed).
- [!] `2026-11-29 01:20Z` Both optimisations failed: a worker hit the one-hour wall timeout. Cause: below 50 000 connections the runner reconstructs a point-only anatomy on every import (O(n²), display/export only). Fix (commit after 92afa65): the workers inherit `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS` (set to 1). The timed-out job (102 cells removed) then completes in 134 s and passes (D-BANC-008). The session then paused on an account spend limit until 07:00Z.
- [x] `2026-11-29 07:09Z` Relaunched with lower memory requests, per the new rule that gpu-b keeps at least 16 GB free: gpu-b job 4677 (12 CPUs, 10 workers × 2 GiB, controller 6 G, `--mem=26G`; 36 GB free before) runs optimise, validate and export; gpu-a job 4678 (8 workers, `--mem=24G`; 34 GB free before) runs the contrast's optimise and validate. Completed jobs are reused by job ID.
- [x] `2026-11-29 07:31Z` gpu-b job 4677: `optimise` (gnat-group-elimination, 315 proposals in 60 rounds, 23 min) selected `cand-13239690559f`: hidden 1771 → 219 (premotor 1632 → 80), synapses 53 091 → 5 462, step p50 15.8 → 1.66 ms. `validate --split locked-validation`: behavioural_preservation passed. `export` + `verify-bundle`: validated, re-import ok, reproduces validation.
- [x] `2026-11-29 07:40Z` `cargo test -p aarnn-connectome-import` (local, MemoryMax 8 G): 4 + 6 pass. With `--features explorer-check` (gpu-b job 4704, MemoryMax 5 G): 4 + 7 pass. The fixture tests now read the scale from the config.
- [x] `2026-11-29 07:45Z` 0.08 contrast on gpu-a (job 4678): baselines pass; 448 premotor and 96 motor cells participate in GNATs (calibration `uncertain`); optimise running (1104 cells removed at 89 evaluations, 1213 at 177). Still running at hand-off (`gpu-a:~/banc-leg-t1-s008/slurm-4678.out`). Finished at 08:38Z: budget exhausted at 600 proposals, candidate `a5319be7` (1260 premotor neurons removed, synapses 53 091 → 18 063). Locked validation **failed** (forward-bdn2 1 of 2 trials, feco-left 2 of 2; one readout each).
- [x] `2026-11-29 08:20Z` Closed-loop profile `drosophila_banc_leg_t1` (`aarnn-connectome-import profile`, config `configs/connectome/drosophila_banc_leg_t1.closed-loop.toml`) and harness `adapters/mujoco/examples/banc_closed_loop.rs` (built on gpu-b, Slurm jobs 4712/4715, 8 G caps). Smoke run: intact BDN2, 43 readouts active, the front legs move, the body stands.
- [x] `2026-11-29 08:45Z` Closed-loop matrix (gpu-b, Slurm jobs 4714/4716; 13 networks × 4 conditions; 2 GiB per run; gpu-b kept ≥ 18 GB free). The GNAT candidate is equivalent in 3 of 4 conditions; under BDN2, 2 of 139 readouts leave the tolerance. Random same-size reductions and shuffled connectomes are never equivalent. With a 0.005 floor the GNAT candidate keeps 121-128 of 139 readouts (noise floor 133-139, controls 91-109). Results in banc-leg-extract.md section 9b.
- [x] `2026-11-29 20:41Z` 0.08 contrast rerun with six development seeds (gpu-a, Slurm job 4748; suite `banc-leg-t1-open-loop-v1-dev6`, development 1-6, locked 101-104; 16 workers, nice 10, scope MemoryMax 28 G). Budget exhausted at 600 proposals; candidate `dd0102b4` keeps 371 premotor neurons (1261 removed, synapses 53 091 → 18 089, step p50 17.9 → 4.1 ms). Locked validation **passed** (8 tasks, 4 of 4 trials); export validated. 1246 of its removals are shared with the failed two-seed candidate.
- [x] `2026-11-29 20:57Z` Closed-loop matrix at 0.08 (gpu-b, Slurm job 4749; 14 networks × 4 conditions; profile rebuilt for the 0.08 extract, `6e3c98ac`). Both 0.08 GNAT candidates stay at the noise floor, also at the 0.005 floor (129-135 of 139 readouts against 130-139); the six-seed one is equivalent in 3 of 4 conditions (left turn: 2 readouts out), the two-seed one in 4 of 4. Random same-size reductions (97-105) and shuffled connectomes (103-114) are never equivalent. Results in banc-leg-extract.md sections 8 and 9b.
- [x] `2026-11-29 22:42Z` Proprioceptive contract `banc-leg-t1-open-loop-proprio-v1` (15 tasks, development 1-4, locked 101-104) at scale 0.05 (gpu-a, Slurm job 4750): search complete at 396 proposals, candidate `ac23f303` keeps 139 premotor neurons (1493 removed, synapses 53 091 → 8 285, step p50 16.0 → 2.1 ms); locked validation passed, all 15 tasks 4 of 4; export validated.
- [x] `2026-11-29 22:50Z` Closed loop of that candidate (gpu-b, Slurm job 4751; intact, noise-floor and control traces reused from jobs 4714/4716): equivalent in all four conditions (139 of 139 readouts, posture ≤ 0.012 rad); at the 0.005 floor 123-134 readouts against 121-128 for the 8-task candidate and 133-139 for the noise floor. Random reductions of the same size (96-109 at the 0.005 floor) and shuffles (91-100) stay far below.

## Validation and acceptance

Results, commands and evidence are in `docs/connectome-explorer/banc-leg-extract.md` sections 7, 8, 10 and 12. Acceptance for this plan:

- converter tests pass, with and without `explorer-check`;
- the intact extract passes its own contract on both splits;
- the selected candidate passes locked validation and its exported bundle reproduces it.

All three hold. Not run: the explorer integration tests (`explorer_e2e` and the others; only `--lib` was run after the explorer changes), clippy (not in the pinned toolchain), and any closed-loop or biological validation.

## Rollout, compatibility and rollback

The converter is a new crate and the configs are new files; removing them reverts the work. No schema, runtime or persisted-state change.

## Risks and mitigations

- Dense execution cost at H ≈ 1800: measure before choosing the suite size; reduce seeds and durations rather than the circuit.
- The existing optimiser does not scale to thousands of candidates (O(H) single-ablation screen and beam children per round): see Decision Log D-BANC-003.
- Weight scale is uncalibrated biology: declared, recorded in the assumption version, and an ensemble is listed as an open item.

## Surprises & Discoveries

- 2026-11-28: oDN1 is DNg97 in BANC (codex `other_names`), BDN2 is DNg100, P9 is DNp09.
- 2026-11-28: leg motor neurons predict GABA (260 of 391) though fly motor neurons are glutamatergic (30 verified glutamate). Motor-neuron central outputs are therefore not modelled.
- 2026-11-28: the runner's import rebuilds the morphology twice per import for compiled explorer networks (`use_morphology = false`); at 1771 hidden cells it costs minutes per trial (D-BANC-004).
- 2026-11-28: running several `Runner`s on threads of one process with `RAYON_NUM_THREADS=1` serialises them on the single global Rayon thread; the explorer avoids this with one process per worker, the calibration probe sets `RAYON_NUM_THREADS` to its thread count.
- 2026-11-28: the existing `drosophila_banc` body's 48 outputs are 27 descending and 21 motor neurons; not reused as wiring.

## Decision Log

- D-BANC-001 (2026-11-28) Motor neurons as hidden cells with readouts. Evidence: in the T1 selection, direct descending -> motor synapses are about 9 % of descending output (27 208 of 305 518) and the native format has no sensory -> output slot. Alternative: motor neurons as outputs (`motor_mode = "output"`), which drops those synapses; kept as a configuration option. Consequence: 139 extra hidden cells, declared protected in the optimiser profile.
- D-BANC-003 (2026-11-28) A scalable optimiser method in `crates/aarnn-explorer` (strictly necessary edit). The existing search screens every hidden cell with one full suite evaluation and its beam evaluates beam_width × hypotheses children per removal round, so with about 1600 candidates a 400-proposal budget would remove at most one cell beyond the structurally inert set. Added `optimisation.method = "gnat-group-elimination"` (`optimise.rs::GroupSearch`): candidates ordered by ascending GNAT participation, a ladder of prefix sizes evaluated in parallel per round, largest passing prefix accepted, a cell kept when every size down to 1 fails. Every accepted state is fully re-evaluated (cumulative revalidation is kept). The change is additive (new constant, a branch around the screen and beam, one entry in the `config.rs` allowed list) to keep the merge with the sparse-backend branch small. Unit tests: `group_search_*` in `optimise.rs`.
- D-BANC-004 (2026-11-28) Runner maintenance policy for explorer workers. Every trial re-imports the snapshot, and the runner's import rebuilds the morphology (`rebuild_morphology`, twice per import) even with `use_morphology = false`: about 6 minutes per trial for this extract. `NM_REALTIME_IPC=1` (the runner's realtime policy: skip import morphology rebuilds, growth, metabolic, pruning, weight-maintenance and connection-presence passes) leaves the output and event digests of the probe trial unchanged and makes it 15 times faster. The worker environment is cleared, so `worker.rs` now passes `NM_REALTIME_IPC` through and records it in each job result's `meta.runner_env`. Job IDs do not include it, so a project is run entirely with or entirely without it; the equivalence check runs in a separate project.
- D-BANC-005 (2026-11-28) Contract timing: 400 ms trials (drive from 50 ms, measure 100-400 ms), a 200 ms rest task, 2 development and 2 locked seeds. The network is deterministic apart from the ±4 ms onset jitter, so more seeds add little; one evaluation is about 2.6 simulated seconds per seed.
- D-BANC-006 (2026-11-28) Weight scale 0.05, by a declared rule: the largest value on a 0.01 ladder at which the contract's drives keep task-specific motor patterns. Evidence: calibration table in banc-leg-extract.md section 5. Alternative considered: a larger scale that reaches more motor neurons; rejected for the main run because every drive then produces the same pattern, which makes the contract uninformative. It is run as a contrast instead.
- D-BANC-007 (2026-11-28) Execution on gpu-b/gpu-a through Slurm allocations (the local host had a load of 40-66 from other agents' builds). Each allocation reserves the CPUs; memory is capped by systemd user scopes inside it, because this cluster's Slurm does not constrain memory (`proctrack/linuxproc`, `task/affinity`).
- D-BANC-008 (2026-11-29) `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1` in explorer workers. The point-only reconstruction is stored only for display and snapshot export (`runner.rs`: `procedural_reconstruction` is never read by `step`). The intact extract already skips it (53 091 connections > 50 000), so the setting makes every candidate behave like the intact source.
- D-BANC-009 (2026-11-29) Memory rule from the user: check `free -g` and load before each run, cap with Slurm `--mem` plus systemd `MemoryMax`, keep at least 16 GB free on gpu-b (it also hosts Gail's GPU model, an AARNN worker and replicates; otherwise use cpu-a, cpu-c or cpu-e), and keep local runs at 12 GB or less.
- D-BANC-002 (2026-11-28) Transmitter source: `neurotransmitter_verified` when it names exactly one fast transmitter, else the prediction (`nt_source = "verified-then-predicted"`); glutamate inhibitory (GluCl), switchable; other transmitters excluded with their cells.

## Outcomes & Retrospective

- **Outcome.** Under an 8-task open-loop contract, the GNAT-guided search removed 95 % of the premotor neurons of a real connectome extract while keeping every motor readout within 10 % + 0.02, against −2.8 % for the designed 143-cell circuit.
  - The difference measures the contract, not the fly. 1415 of the 1632 premotor cells are silent under these drives at the calibrated scale.
  - The 80-cell core is what these drives need.
- **Model regimes.** With one global count-to-weight scale, the extract has two regimes: sparse, task-specific propagation (≤ 0.05), or a shared network-wide mode that every drive ignites (≥ 0.06). Weights that are uniform in synapse count are therefore not enough for DN-specific motor patterns that also reach most motor neurons.
- **Engineering lessons.**
  - The dense runner re-import dominated the cost: a morphology rebuild and an O(n²) point reconstruction on every trial.
  - The optimiser needed a search whose cost does not grow with the number of candidate cells.
  - Both fixes are small explorer changes, recorded in D-BANC-003, D-BANC-004 and D-BANC-008.
- **Closed loop.** The open-loop reduction keeps most in-body function at the contract tolerance, far better than same-size random reductions or rewired networks. Proprioceptive feedback recruits cells the open-loop contract never exercised, and they carry a weak part of the motor output. The next contract should include closed-loop or proprioceptive tasks.
- **Proprioceptive tasks.** Adding seven proprioceptive tasks to the contract kept 59 more premotor cells (139, −91.5 %) and made the reduction equivalent in all four closed-loop conditions; the weak output at the 0.005 floor improved from 121-128 to 123-134 (noise floor 133-139).
- **0.08 contrast.** With six development seeds instead of two, the 0.08 reduction (−77 % premotor) passes locked validation. In the body, both 0.08 candidates stay at the noise floor, while random same-size reductions and rewired networks do not. At 0.08 every open-loop drive ignites the shared mode, so the open-loop contract already exercises most of the cells that proprioception recruits; at 0.05 it does not, and the 95 % reduction loses a weak proprioceptive component.
- **M5 body mapping, plan (historical; steps 1-3 were partly done on 29 Nov as a harness profile).** The mapping file is done (section 9 of the doc).
  1. Compile a profile `drosophila_banc_leg_t1` alongside `drosophila_banc`, with `scripts/embodiment_legacy.py` or the embodiment compiler. Its sensors are the 1115 extract inputs, its outputs the 139 readouts, and each actuator `readout` comes from the body map's coefficients. Verify each joint's sign against the muscle action, for example by driving tibia-flexor motor neurons alone.
  2. Add a transducer for leg proprioception: joint angle and velocity to the FeCO, hair-plate and campaniform inputs of the same leg. The body has no such sensors yet.
  3. Run a closed-loop BDN2 drive with the intact extract and with the candidate in `aarnn-mujoco`, and compare stepping. The middle and hind legs need the six-leg extract, which needs the sparse backend.
- **Open items.**
  - Run the glutamate and scale ensembles.
  - Broaden the contract: more descending populations, rhythmic proprioceptive input, per-joint reflexes.
  - Run `explorer_e2e` and clippy.
  - Rerun the 0.08 search with a larger budget: both 0.08 searches stopped at 600 proposals.
  - Repeat the closed-loop matrix with several runs per condition (onset jitter, sensor noise), so that candidates can be told apart inside the noise floor.
  - Compile `drosophila_banc_leg_t1` into a real embodiment profile (sim/content/embodiments) and verify joint signs.
  - Run closed-loop walking with the six-leg extract once the sparse backend lands.
  - Replay recorded closed-loop sensor traces as open-loop contract tasks: the tonic proprioceptive drive recovers part of the weak in-body output (123-134 of 139 at the 0.005 floor, noise floor 133-139) but not its motion-dependent part.
