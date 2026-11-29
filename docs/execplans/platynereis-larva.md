# Platynereis 72 hpf larva: connectome, body, contracts and GNAT reduction

This ExecPlan is a living document maintained under `.agent/PLANS.md`.

## Purpose and observable outcome

Build a simulated *Platynereis dumerilii* 72 hpf larva (body and water-column environment) driven by its whole-body synaptic connectome (Verasztó et al. 2025, eLife 13:RP97964), and test whether the explorer's GNAT-guided reduction preserves its behaviour, against random and degree-preserving shuffled controls.

Observable outcomes:

- the dataset, checksums and `SOURCE.md` on qc01 (`/home/srv-archive/connectomes/platynereis_72hpf/`);
- `platynereis convert` writes an executable `aarnn-explorer-sparse-v1` network that the explorer imports;
- the embodiment profile `platynereis_larva` (`sim/content/embodiments/generated/platynereis_larva.{xml,json,config.json}`) loads in native MuJoCo 3.17;
- behaviour contracts (open-loop explorer suite and closed-loop body trials) with a full-network baseline;
- GNAT analyse/optimise/validate results scored against the baseline, with random and shuffled controls;
- `docs/connectome-explorer/platynereis-larva.md` reports the numbers and limitations.

## Specification authority and traceability

The work is an explorer study and a new designed body. It changes no logical-time, ownership, durability or management semantics, and touches no `INV-*` invariant. Biological claims are bounded as in `docs/connectome-explorer/functional-validation.md`: deterministic and contract verdicts are verification of the model, never evidence of biological adequacy (AGENTS.md, "Testing and validation").

## Prerequisites and phase boundary

- Explorer as merged in `b9647b7` (connectome explorer, sparse importer, GNATs, beam optimiser, `derive`, `experiment`).
- Embodiment compiler `scripts/embodiment.py` and the native MuJoCo 3.17 adapter.
- No phase gate is opened or closed by this work.

## Scope

1. Download and provenance (qc01).
2. A Rust converter (`tools/platynereis`, binary `platynereis`) to `aarnn-explorer-sparse-v1`.
3. The `platynereis_larva` body and water-column environment.
4. Import, baseline, behaviour contracts, GNAT analyse/optimise/validate.
5. Controls: equal-size random reductions over seeds; a degree-preserving shuffled connectome.
6. Report.

## Non-goals

- No edits to `docs/connectome-explorer/drosophila.md` or to `crates/aarnn-explorer` execution internals (other agents own them).
- No dataset file in the repository; no pull request (CI is busy); no deployment.
- No claim that the model reproduces larval behaviour quantitatively.

## Repository orientation

- Workspace root: the worktree root; members in `Cargo.toml` (`tools/platynereis` added).
- Explorer: `crates/aarnn-explorer` (CLI `aarnn-explorer`); sparse importer `src/model.rs::from_sparse`, compiler `compile_native` (single hidden layer; slots sensory→hidden, hidden→hidden, hidden→output only).
- Embodiment compiler: `scripts/embodiment.py` with per-body modules (`scripts/embodiment_salamander.py` is the model); scenes in `scripts/embodiment_scene.py`; outputs in `sim/content/embodiments/generated/`. Pinned Python: `target/robot-mujoco-venv` (MuJoCo 3.17.0) in the main checkout.
- Native MuJoCo adapter: `adapters/mujoco` (`native::Physics`, `world::World`, `legacy.rs` sensor kinds); test `adapters/mujoco/tests/native.rs` counts generated models.
- Build: `CARGO_BUILD_JOBS=6`, memory-capped with `systemd-run --user --scope -p MemoryMax=16G -p MemorySwapMax=0`.

## Architecture and safety constraints

- Converter: every input pinned by SHA-256 in `configs/connectomes/platynereis_72hpf.toml`; IDs are CATMAID skeleton IDs as strings.
- Roles: all included neurons are `hidden` (so synapses onto sensory neurons and sensory-neuron→effector synapses keep native slots); effector cells are `output`; `sensory` channels are the body's transducers projecting onto the sensory neurons they stimulate (the C. elegans import pattern).
- Heavy runs are memory-capped; large artefacts stay on qc01 or in `target/`.

## Milestones

- M1 Data: zip, checksums, extraction, CATMAID positions, `SOURCE.md` on qc01.
- M2 Converter: `platynereis convert` with report; unit tests; explorer import succeeds.
- M3 Body: `platynereis_larva` profile generated, loads in native MuJoCo; fluid drag at larval scale verified numerically.
- M4 Contracts and baseline: suite generated; full baseline passes its own contract; closed-loop behaviours measured.
- M5 GNAT: analyse; bulk GNAT reduction tested by `experiment`; optimise/validate on the remainder.
- M6 Controls: random equal-size reductions (several seeds) and a shuffled connectome scored against the baseline.
- M7 Report and push.

## Progress

- [x] `2026-11-28 22:07Z` Zenodo zip downloaded to qc01; MD5 `d3b0709f94570b5eb6bb71e7263dfab3` equals the Zenodo record.
- [x] `2026-11-28 22:08Z` Extracted on qc01 (2.7 GB). LICENSE is GPL-3.0 text; README, CITATION.cff and Zenodo say CC BY 4.0.
- [x] `2026-11-28 22:33Z` CATMAID project 11 roots for all 2,675 graph nodes (HTTP 200 for all).
- [x] `2026-11-28 22:50Z` Soma-tag positions for all 2,675 nodes (`catmaid/soma_project11.jsonl`): 2,202 tagged, root = soma for 2,144; soma tag preferred, root fallback. `SOURCE.md`, `MD5SUMS`, `SHA256SUMS` written on qc01.
- [x] `2026-11-28 22:47Z` Converter (`tools/platynereis`, `platynereis convert`): 798 hidden neurons, 421 effector outputs, 10 transducers, 5,195 synaptic edges (14,086 synapses). `cargo test -p aarnn-platynereis`: 5 passed. Explorer import: `declared-cold-start`, executable.
- [x] `2026-11-28 22:55Z` Body `platynereis_larva` generated (`scripts/embodiment.py --profiles platynereis_larva`); registry diff is the new entry only.
- [x] `2026-11-28 23:05Z` MuJoCo fluid check (`fluid_check.py`, pinned venv): ellipsoid fluid model + implicitfast at 2 ms gives 0.996 x Stokes translational and 0.995 x Stokes rotational drag at 1000:1; no engine buoyancy (per-body `gravcomp` used).
- [x] `2026-11-28 23:25Z` Closed-loop harness `platynereis-trials` (feature `sim`) built; brainless calibration: 0.60 mm/s, rotation period 0.72 s, helix radius 17 um, pitch 430 um, upward (bottom-heavy).
- [x] `2026-11-28 23:45Z` Dynamics calibrated with `platynereis-trials --probe` (scale sweep 1.0/0.4/0.25/0.15/0.1, then four converted variants): scale 0.3, ciliated tonic 4.0 (rest release 0.278), neuromuscular gain 12, 500 ms vibration. Local step 20 ms; qc00 7.4 ms (p50).
- [x] `2026-11-28 23:53Z` Release builds on qc01 (`/home/pbisaacs/platy-build`, glibc 2.39 of the nodes): explorer, `platynereis`, `platynereis-trials` (MuJoCo copied from qc00). Runs staged under `qc00:/home/pbisaacs/platy-run` and `qc04:/home/pbisaacs/platy-run`.
- [x] `2026-11-29 00:10Z` Native tests: `cargo test --release -p aarnn-mujoco --features native --test native` 14 passed (30 models); `cargo test --release -p aarnn-embodiment` 29 passed.
- [!] `2026-11-29 00:06Z` Node workers killed twice: explorer workers run in `systemd-run --user` scopes, which die with the last SSH session on nodes without lingering (and qc04 OOM with ~8 GB free). Fixed by `AARNN_EXPLORER_NO_OS_LIMITS=1` inside Slurm allocations (job cgroup bounds memory); results record `enforcement: advisory`.
- [x] `2026-11-29 00:22Z` Full baselines (Slurm 4657, qc00): development and locked-validation pass 24/24 trials each.
- [x] `2026-11-29 00:25Z` GNAT analysis `full-dev-gnat`: 495 of 798 hidden cells have no GNAT participation.
- [x] `2026-11-29 00:45Z` Bulk experiment (4659): participation <= 0, 1, 3 (495 cells) passes 6/6; <= 10 (556) fails startle.
- [x] `2026-11-29 00:24Z` Control baselines (4658): shuffles s1-s3 pass 1/6 (49-61 % of criteria against the full network); sign-ensemble s1-s3 3/6 (85-94 %).
- [x] `2026-11-29 00:20Z` Closed loop (local, 25 ms/step): full network 3 seeds, brainless 3 seeds, shuffles 1 seed each; `platynereis behave`.
- [x] `2026-11-29 07:10Z` Random 495-cell removals, seeds 1-8 (4666): 1/6 tasks each, 76.3-77.6 % of criteria.
- [x] `2026-11-29 07:20Z` Closed loop on qc04 (4670, 8 GB cap): GNAT-reduced 12/12 readouts; random 6-8/12, all lose UV, pressure and startle responses.
- [x] `2026-11-29 07:27Z` Ensemble robustness (4668): the v1 GNAT set passes 6/6 (100 %) in each sign-ensemble member against its own intact network.
- [x] `2026-11-29 07:47Z` Include-developing variant (4692, qc04): 3/6 tasks against v1 (light identical, UV/pressure 94.9 %, startle 78.7 %).
- [x] `2026-11-29 08:40Z` Locked split (4710, qc04 project copy): GNAT set 6/6; random seeds 1-4 1/6 each.
- [!] `2026-11-29 09:06Z` The 400-proposal beam run was cancelled after screening (36 evaluations per ~6 min). It was rerun with budget 108 (4721), reusing the cached jobs. Cached reuse needs the same absolute project path (the job hash includes `snapshot_path`).
- [x] `2026-11-29 09:31Z` Optimise/validate/export/verify (4721): candidate `b2111d19…`, 292 hidden (505 inert-removed + 1 beam), locked `behavioural_preservation: passed`, bundle `validated`, `reproduces_validation: true`.
- [x] `2026-11-29 09:35Z` Closed loop of the final 292-cell network (4723, qc04): 12/12 readouts.
- [x] `2026-11-29 09:51Z` Final 506-cell set ablated in the full network (4722, qc04): 6/6 on development (100 % of criteria) and locked validation.
- [x] `2026-11-29 09:55Z` Branch pushed to origin (no PR).

## Validation and acceptance

To be filled with exact commands and results.

## Rollout, compatibility and rollback

Additive: a new workspace tool, a new config, a new body profile and documentation. Removing them restores the previous state; no persisted schema changes.

## Risks and mitigations

- Explorer beam search on ~1,000-cell networks: it extends each beam state by every passing single ablation, so a budget is exhausted after about one round. Mitigation: GNAT-guided bulk reduction tested as a whole by `experiment`, then the beam optimiser on the remainder.
- Unknown receptor signs (no GABAergic type is annotated): declared per edge, with a sign ensemble.
- Larval scale in MuJoCo (masses ~1e-9 kg below MuJoCo's minimum inertia): dynamically similar 1000:1 model (see Decision Log).

## Surprises & Discoveries

- `supplements/connectome_graph.txt` stores neuron names as an R named vector whose positional order differs from the node order (only 307 of 2,675 positions agree); names must be read by their skeleton-ID keys. With keys, names agree with cell types (e.g. all 23 prototroch cells are `prototroch_*`).
- Six typed neurons (MNring x2, MBmouth x2, MNchae, INcomm-Upstairs) have class `other` in the graph; their Supplementary Table 1 class is used.

## Decision Log

- D-001 (2026-11-28) Developing neurons excluded: neuronal skeletons without one of the 202 neuronal cell types; the paper defines them as having no or very few synapses. Fragments (no soma), class `other` and untyped effectors are excluded too. Counts and dropped synapses are in the conversion report.
- D-002 (2026-11-28) All neurons hidden, effectors outputs, sensory channels are body transducers (see Architecture).
- D-003 (2026-11-28) Ciliated band cells are graded outputs whose release encodes closure (arrest) drive, with a tonic resting release; serotonergic synapses onto ciliated cells are inhibitory (faster beating), all other assumed or transmitter-derived signs excitatory.
- D-004 (2026-11-28) Body at 1000:1 dynamic similarity (length x1e3, time x1, viscosity x1e6, gravity x1e3) in MuJoCo's ellipsoid fluid model; buoyancy through per-body `gravcomp`. Evidence: Stokes drag within 0.5 %; real inertias are below MuJoCo's minimum.
- D-005 (2026-11-28) Cilia are scene-declared body-fixed force generators (like the crow's panels), not MuJoCo actuators; muscles are joint motors. The connectome binds to the body only in `platynereis-trials` (pooling effector cells onto band sectors by azimuth); the generic AER path does not pool.
- D-006 (2026-11-28) Dynamics assumption `platynereis-72hpf-dyn-v1` chosen by the probe sweep (selective circuit recruitment without runaway); recorded in every source.
- D-007 (2026-11-29) GNAT-guided bulk reduction tested by `experiment` before the beam optimiser, because the beam search evaluates every passing single ablation per state and round (budget exhausted after one round on this network).
- D-008 (2026-11-29) Explorer workers on Slurm nodes run with `AARNN_EXPLORER_NO_OS_LIMITS=1` (advisory enforcement; the allocation's cgroup enforces memory).

## Outcomes & Retrospective

**Outcomes.** All milestones M1-M7 are complete; the results are in `docs/connectome-explorer/platynereis-larva.md`.

- **M1 data:** on qc01 with `SOURCE.md`, MD5 and SHA-256 sums.
- **M2 converter:** tested.
- **M3 body:** generated, with the native suite passing on 30 models.
- **M4 contracts and baselines:** the full network passes on both splits.
- **M5 GNAT:** the bulk set is 495 cells, 6/6 tasks on both splits and 12/12 closed-loop readouts; the 292-cell candidate is validated and its bundle verified.
- **M6 controls:** random reductions 1/6 and shuffles 1/6; the sign ensemble robust 6/6.
- **M7 report and push:** done.

**What would change the result.**

- **Uniform signs.** With almost no known inhibition the model is excitable. Measured receptor signs or calcium imaging would replace the calibration.
- **The pressure response** has the wrong sign. It needs mechanisms outside a synaptic connectome.
- **The beam search** removes one cell per round at about 100 full evaluations each. On a redundant connectome, further reduction needs grouped or bulk proposals.

**Lessons.**

- Explorer workers on the Slurm nodes need `AARNN_EXPLORER_NO_OS_LIMITS=1`.
- Cached job reuse requires identical absolute project paths.
- qc04 OOMs with several full-size workers.
