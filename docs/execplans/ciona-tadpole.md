# Ciona tadpole larva: connectome, body, contracts and GNAT reduction

This ExecPlan is a living document maintained under `.agent/PLANS.md`. A new session resumes from `Progress` (newest last); the study's results live in `docs/connectome-explorer/ciona-tadpole.md`.

## Purpose and observable outcome

Simulate a *Ciona intestinalis* tadpole larva, body and environment, driven by its real connectome (Ryan, Lu and Meinertzhagen 2016), and test whether GNAT-guided reduction (`aarnn-explorer`) preserves its behaviour:

1. the eLife source data on qc01 with provenance (`SOURCE.md`, MD5s);
2. a Rust converter to `aarnn-explorer-sparse-v1` with exact IDs, roles, cell types, Kourakis 2019 signs, positions, chemical depths, gap junctions and a versioned `dynamics` declaration;
3. a MuJoCo body `ciona_tadpole` (trunk, segmented tail, muscle bands from the five motor-neuron pairs, scale-appropriate fluid, ocellus/otolith/touch sensors) in a water column with a directional lamp;
4. open-loop explorer contracts and closed-loop trials for swimming, shadow response, gravitaxis and touch; GNAT analyse/optimise/validate; every reduced network scored against the full network;
5. controls: random reductions of the same size over several seeds and a degree-preserving shuffled connectome;
6. a report (`docs/connectome-explorer/ciona-tadpole.md`).

## Specification authority and traceability

- Offline analysis product under the explorer's authority (`docs/execplans/connectome-explorer.md`); nothing changes production scheduling, learning or I/O routing.
- Invariants touched: `INV-008` (deterministic replay: every trial is seeded; the closed loop is single-process lock-step), `INV-016/017` (no live AER, robot, audio or HID bindings: the closed loop owns its physics and records results to files).
- Scientific references: Ryan et al. 2016 eLife 5:e16962 (connectome, CC BY 4.0); Kourakis et al. 2019 eLife 8:e44753 (transmitters, CC BY 4.0); Theilman et al. 2023 arXiv:2306.16684 (GNATs, via the explorer).

## Prerequisites and phase boundary

The explorer (branch `connectome-explorer`, merged in PR 44) is the reduction engine. Its execution internals (`crates/aarnn-explorer`) and `docs/connectome-explorer/drosophila.md` are being changed by other agents and are not edited here.

## Scope

Data provenance, converter, body/environment, closed-loop harness, contracts, GNAT runs, controls, report.

## Non-goals

- No claim of biological equivalence: the dynamics are declared assumptions.
- No registration of `ciona_tadpole` in `scripts/embodiment.py`'s registry (see D-CT-004).
- No deployment, live brain or hardware.

## Repository orientation

Recorded 2026-11-28 22:30Z (worktree `.claude/worktrees/agent-a244805e34011f3f8`, branch `ciona-tadpole` from `b40bc2a`).

- New crate `tools/ciona-tadpole` (workspace member):
  - `ciona-connectome` (no runtime dependency): `convert`, `shuffle`; modules `xlsx` (bounded ZIP/XML reader, inflate via `flate2`), `dataset` (reconciliation, transmitters), `sparse` (interchange, shuffle);
  - `ciona-sim` (feature `sim`; needs `AARNN_MUJOCO_DIR`): `probe`, `suite`, `closed-loop`; uses `aarnn_explorer::exec::run_with` (the explorer's worker recipe) and the MuJoCo adapter's `native::Physics` and `legacy::Senses`.
- Assumptions: `configs/connectomes/ciona_ryan2016_v1.json` (`assumption_version` inside).
- Body: `scripts/embodiment_ciona.py` (generator, run with the pinned MuJoCo Python env) -> `sim/content/embodiments/generated/ciona_tadpole.{xml,json,config.json}`.
- New sensor kinds: `legacy-light` (point lamp, modes `lum`/`dark`/`off`) and `legacy-gravity` in `adapters/mujoco/src/legacy.rs`; `Scene.light` (`LightSource`) and `Sensor.tau_s` in `crates/aarnn-embodiment/src/aer.rs`.
- Build: `cargo build --release -p aarnn-explorer` (18 min under load); `AARNN_MUJOCO_DIR=$HOME/Developer/mujoco-3.17.0 cargo build --release -p ciona-tadpole --features sim --bin ciona-sim`. The adapter enables `serde_json/float_roundtrip`, so `ciona-sim` links its own build of the runtime (see Surprises).
- Data: `qc01:/home/srv-archive/connectomes/ciona_ryan2016/` (raw xlsx, Kourakis 2019 files, `SOURCE.md`, `MD5SUMS`, `SHA256SUMS`, `download.log`). Converted documents are written outside the repository (not committed).

## Architecture and safety constraints

- Receptor cells keep their IDs as hidden cells (so their own synapses and gap junctions are kept); each is driven by one transducer channel `in.<cell>` (role `sensory`). The four pooled muscle columns `mul`, `mulm`, `mur`, `murm` are the outputs; the ten motor neurons reach them through their real NMJ depths.
- Unknown-sign chemical edges are excluded from the executable document and listed in the conversion report; the structural document keeps them as unknown.
- Closed loop: single process, deterministic per seed; one frame (2 ms) sensorimotor latency.

## Milestones

| Milestone | Behaviour at the end | Gate |
|---|---|---|
| CT-1 | Data on qc01 with SOURCE.md and checksums | `md5sum -c MD5SUMS` on qc01 |
| CT-2 | Converter produces executable + structural sparse documents; explorer imports both | `aarnn-explorer import` (declared-cold-start / structural-only) |
| CT-3 | Body and water column compile; programmed beat swims; new sensors implemented | `embodiment_ciona.py --check`; calibration table |
| CT-4 | Dynamics produce alternating beats and sensory responses (open loop) | `ciona-sim probe` |
| CT-5 | Contracts (explorer suite + closed-loop trials) and full-network baseline | `aarnn-explorer baseline`, `ciona-sim closed-loop` |
| CT-6 | GNAT analyse/optimise/validate/export; reduced networks scored | explorer records |
| CT-7 | Controls: random reductions (several seeds), degree-preserving shuffle | explorer `experiment`, closed loop |
| CT-8 | Report and hand-off | `docs/connectome-explorer/ciona-tadpole.md` |

## Progress

- [x] `2026-11-28 22:05Z` Read `AGENTS.md`, `.agent/PLANS.md`, explorer README, data-formats, methods, functional-validation, g2-salamander. Created branch `ciona-tadpole`.
- [x] `2026-11-28 22:18Z` CT-1: 7 Ryan 2016 xlsx (3.37 MB) and 5 Kourakis 2019 files on qc01 with `SOURCE.md`, `MD5SUMS`, `SHA256SUMS`, `download.log`.
- [x] `2026-11-28 22:40Z` CT-2: converter built; 237 cells (82 receptor cells + 82 transducers, 4 muscle outputs), 1769 signed chemical pairs, 1221 unknown-sign pairs excluded (96 presynaptic cells), 13 NMJ pairs, 428 gap pairs; explorer import: executable `declared-cold-start` (1864 chemical incl. transducers/NMJ, 428 electrical), structural `structural-only`.
- [x] `2026-11-28 22:50Z` CT-3 (part): body generated (82 sensors, 8 tail motors); programmed-beat sweep chose notochord 2e-3 N m/rad, gear 2.4e-3 N m, armature 2e-9, conduction delay 2.5 ms/segment.
- [x] `2026-11-28 22:55Z` `ciona-sim` built (`probe`, `suite`, `closed-loop`, `battery`, `score`, `contract`).
- [x] `2026-11-28 23:00Z` CT-4: dynamics sweeps (`ciona-sim probe`, ~40 variants): all-graded v1 left the MG silent; CH motor-ganglion cells with tonic MGIN drive give ~10-12 Hz bursting; depth-proportional gaps synchronise sides (diagnostic: removing only MGIN1L-MGIN1R gives antiphase +0.34); final v1 = CH MG cells, glycine x6, gaps 0.005/um, gravity transducer 2: partial alternation (open-loop antiphase -0.45, i.e. still mostly in phase). Recorded in `configs/connectomes/ciona_ryan2016_v1.json`.
- [x] `2026-11-28 23:02Z` CT-5 (part): suite `examples/explorer/tasks/ciona_open_loop.toml` (11 tasks, 800 ms, dev seeds 1-2, locked 101-104) generated from the body's pose sensors; profile `configs/explorer/ciona.toml`.
- [!] `2026-11-28 23:12Z` First `analyse` failed: `events must be sorted by (tick, micro, neuron, id)` (explorer capture writes a tick's spikes before graded-equivalent events). Workaround in the converter (D-CT-006), no explorer edit; pipeline restarted.
- [x] `2026-11-28 23:14Z` Body switched to a 2 ms step (stable with the implicit integrator; one step per frame like every adapter) and 2 ms per-segment conduction delay; full-network closed-loop battery (7 trials x 4 seeds x 4 s) rerun: unchanged by the neuron reordering.
- [x] `2026-11-28 23:25Z` GNAT analysis of the full network: 25.3 GNATs per trial, mean depth 18.4, 99 of 233 hidden cells never in a GNAT, calibration `uncertain` (default threshold). Shuffled controls (seeds 1-3) failed all 11 open-loop tasks. Paralysed control (10 MNs ablated) battery: passive sinking, head-down, like the full network on dz and heading.
- [!] `2026-11-28 23:35Z` Found that head-up and head-down gave identical otolith readings (both antenna axes had no anterior-posterior component). Stopped the optimiser (by PID), fixed `ANTENNA_AXES` (D-CT-008), regenerated body and suite.
- [x] `2026-11-28 23:40Z` Pipeline restarted on a fresh project; full battery, paralysed score and shuffled contracts rerun (shuffles: 0/11 tasks each; closed loop 12, 9, 3 of 28 trial-seeds).
- [x] `2026-11-29 00:32Z` Random controls (`ciona-sim random-plan`, explorer `experiment`, seeds 1-5): uniform k=67/68 0/5 pass; inert + random k=67 1/5, k=68 0/5.
- [x] `2026-11-29 01:22Z` Optimise/validate/export/verify/derive done: candidate `94e2f88c92c3` removes the 66 verified-inert cells + `70` + `AMG1` (233 -> 165 hidden); locked validation passed; bundle reproduces its validation. Beam budget-limited (39/39 singles and 60/60 pairs passed).
- [x] `2026-11-29 07:05Z` Resumed after a stop. New user rule: avoid memory pressure; check `free -g`/load first; local runs capped at 12 GB (systemd-run `MemoryMax=12G`), Slurm runs with `--mem`; avoid qc01 and qc05 for compute. Earlier runs used 16 GB/8 GB scopes. Running (12 GB scope): union test (inert + all 39 dispensable), reduced-network baseline/analyse for the depth report, closed-loop batteries of the reduced network and two random controls.
- [x] `2026-11-29 07:24Z` Union (105 cells) passes development, fails locked (roll-left/right); closed loop 21/28. Reduced network closed loop 26/28; random B k68 s2 27/28; random A k68 s1 20/28. Depth report: max depth 477 unchanged, mean depth 17.6 -> 129 (shallow threads of removed cells gone). Projects, bundle, batteries archived to qc01.

## Validation and acceptance

Results and the full command sequence are in the study document (sections 4-7 and 9). Mechanism checks run so far:

- `cargo test --release -p ciona-tadpole` (converter: xlsx reader, natural order, degree-preserving shuffle; 5 tests) and `--features sim --lib` (adds the beat/antiphase metric; 6 tests): pass.
- `cargo test --release -p aarnn-embodiment` (26, including `point_lamp_schedule_cone_and_ambient`): pass.
- `cargo test --release -p aarnn-mujoco --features native --test native -- all_thirty_native_models_and_reset_snapshots all_profiles_have_explicit_npc_mechanics_and_stop_clears_drives`: pass (30 bodies including `ciona_tadpole`).
- `scripts/embodiment_ciona.py --check`: verified.
- `rustfmt --edition 2024 --check` on every touched Rust file: clean. Clippy is not installed in the pinned toolchain (not-run, as recorded in the explorer plan).
- Explorer: import (`declared-cold-start` / `structural-only`), baseline development and locked (self-reference pass, not quiescent), analyse (22 traces, `effective-delivery-graded-v1`).

Validation (model adequacy) is limited to agreement with the full network under declared assumptions; no biological validity is claimed.

## Rollout, compatibility and rollback

- Additive only: new crate, new optional record fields (`Scene.light`, `Sensor.tau_s`, actuator `conduction_delay_s`, record `timestep_s`/`body_length_m`), two new sensor kinds. Existing records deserialise unchanged.
- Rollback: remove the crate from the workspace and the generated `ciona_tadpole.*` files.

## Risks and mitigations

- Declared dynamics may not produce the behaviours: contracts are relative to the full network, and absent behaviours are reported, not faked.
- One third of the interneuronal contact depth has no stated transmitter: excluded (declared); removals of "dark" cells are reported separately.
- MuJoCo cannot simulate a 1 mm body in SI units: Reynolds-similar scaling (D-CT-002).

## Surprises & Discoveries

- The matrices hold cumulative contact depth (um), not synapse counts; per-pair counts are not published. Edges carry `depth_um`; weights are linear in depth.
- The gap-junction matrix uses other labels (`Cor1`, `165`/`166`, `BPN1`/`BPN2`); 10 pairs are listed in both orders (summed); 8 self-contacts and 20 chemical autapses are left out; 82 chemical entries onto basal lamina are not cell-to-cell.
- Kourakis 2019 gives per-cell transmitter calls only for some cells (PR-9, PR-10, PR-b, PR-e, AMG1-7, the antenna cells); relay classes are assigned by the class majority the text reports (pr-AMG RN 5/8 VGAT, AntRN 8/10 VGAT); prRNs are cholinergic (VACHT/AMPAR); the per-RN heat map (Fig. 3d) is not tabulated.
- `aarnn-mujoco` enables `serde_json/float_roundtrip`; building `ciona-sim` therefore compiles a second copy of the runtime. JSON float parsing may differ by one ulp between `aarnn-explorer` and `ciona-sim`, so closed-loop runs are compared only with closed-loop runs.
- MuJoCo segment inertias of a real-scale (1 mm) larva fall below mjMINVAL; stiff notochord springs on light segments outran the step until the water's added rotational inertia was represented as joint armature.
- The record field name `cell` collides with `Sensor.cell` (camera retina cell, `[usize; 2]`); receptor IDs are recorded as `receptor`.
- `adapters/mujoco/tests/native.rs` enumerates every generated body and asserts exactly 29; adding `ciona_tadpole` makes it 30 (test updated).
- The explorer's capture is ~2-3 ms per runner step for this network (233 hidden, 82 sensory, dense matrices) on the loaded host; the suite was shortened to 800 ms trials and two development seeds.
- A `| head` after `cargo build` in one command killed the build with SIGPIPE; builds now log to files.

## Decision Log

- D-CT-001 (2026-11-28): receptor cells are hidden cells driven by transducer channels; muscles are outputs. Alternative (receptors as `sensory` role) would drop every synapse and gap junction onto receptors (the native format gives sensory channels no inputs).
- D-CT-002 (2026-11-28, amended the same day): Reynolds-similar scaling, lengths x50, time x1, viscosity x2500, MuJoCo ellipsoid fluid model, implicit integrator; step 2 ms (first 0.5 ms; 2 ms proved stable and matches the adapters' one step per frame).
- D-CT-006 (2026-11-28): the converter orders hidden cells spiking-first, then graded, so the explorer's capture emits events sorted by neuron within a tick (it writes spikes before graded-equivalent events, and GNAT construction rejects unsorted events). The proper fix belongs in `crates/aarnn-explorer/src/exec.rs`, which other agents are changing: open issue. In `run_with`, per sub-step the hidden spikes (`last_spk_h[0]`) are pushed in neuron order and then the graded spike-equivalents (`graded_equivalent_rate_h(0)`) in neuron order, so a graded cell with a lower index than a spiking cell breaks the `(tick, micro, neuron, id)` order checked by GNAT construction. Collecting the sub-step's hidden events, sorting them by neuron, and only then assigning sequence IDs would remove the ordering constraint.
- D-CT-008 (2026-11-28): otolith axes point from the otolith to each antenna cell (Ant1 ventral and 35 degrees anterior, Ant2 ventral-right and 35 degrees posterior; Figure 3 puts Ant2 12 um posterior of Ant1 and right of the midline), so both pitch and roll change the readings.
- D-CT-009 (2026-11-28): the closed-loop battery is calibrated with a paralysed network (all MNs ablated, `derive --interventions`): measures it passes are reported as non-discriminating.
- D-CT-007 (2026-11-28): MG dynamics: Izhikevich CH cells for MN/MGIN/ACIN/ddN, tonic MGIN drive 10, glycinergic weights x6, gap conductance 0.005/um (sweep evidence in Progress). Clean alternation was not reached; the contract preserves the full network's own (partly alternating) pattern.
- D-CT-003 (2026-11-28): unknown transmitter -> chemical edges excluded (assumption v1); GABA+glutamate co-expression -> inhibitory (Kourakis's disinhibitory model of PR-II).
- D-CT-004 (2026-11-28): the body has its own generator entry point (`embodiment_ciona.py main`) and is not added to `embodiment.py`/`registry.generated.json`: every generated record's digest includes `embodiment.py`'s hash, so registering would regenerate ~95 files and conflict with concurrent body work. Registration is an open item.
- D-CT-005 (2026-11-28): muscle excitation spreads posteriorly with a 2 ms per-segment conduction delay (2.5 ms before the step change) (Bone 1992 via Ryan 2016), applied by the closed loop.

## Outcomes & Retrospective

Recorded 2026-11-29 07:30Z. All milestones CT-1 to CT-8 are complete; the results are in `docs/connectome-explorer/ciona-tadpole.md`.

**Reduction**

- **Candidate.** `94e2f88c92c3` keeps 165 of 233 hidden cells. It removes the 66 verified-inert cells plus `70` and `AMG1`.
- **Validation.** It passes locked validation, its bundle reproduces that validation, and it matches the full network in 26 of 28 closed-loop trial-seeds.
- **Against the fly.** It removes 2 of the 167 influence-capable cells, against 4 of 143 for the designed fly circuit.
- **Search budget.** The beam was budget-limited. Removing the union of all 105 individually dispensable cells passes development but fails locked validation (roll-left, roll-right).

**Controls**

- **Random reductions.** Size-matched random reductions: 0 of 5 (uniform) and 0 of 5 (inert + 2) pass the open-loop contract.
- **Shuffled connectome.** Degree-preserving shuffles fail all 11 tasks and lose the rhythm in the body.
- **Paralysed body.** It passes 11 of 28 closed-loop trial-seeds, which shows that the gravity and lamp measures do not discriminate.
- **Closed loop is coarse.** Random reductions that spare the motor ganglion pass most closed-loop trials. The open-loop contract is the strict test.

**What went right**

- **Modular tools.** The converter is pure Rust and needs no new dependencies, and the study reuses the explorer's own execution recipe and oracle (`exec::run_with`, `tasks::evaluate`) instead of copying them.
- **Mistakes caught.** The paralysed and shuffled controls exposed weak measures; the pitch-blind otolith was caught by an identical-response check.

**What did not**

- **No clean alternation.** The declared dynamics never produced clean left/right alternation.
- **Little transmitter data.** A third of the interneuronal contacts lack transmitter data.
- **Restarts.** Two restarts (event ordering, otolith) cost about an hour of the shared host, and the search ran at ~2 jobs per minute under host load.

**Open items**

- the `exec.rs` event-ordering fix (D-CT-006);
- registering `ciona_tadpole` in `embodiment.py` (D-CT-004);
- a larger-budget search, or a union search with cumulative validation;
- an alternation-producing dynamics version (v2) and a sign ensemble for the unknown cells;
- a physical touch probe and lamp-relative start poses in the closed loop.
