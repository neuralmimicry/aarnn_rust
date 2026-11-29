# C. elegans whole-connectome GNAT reduction with controls

This ExecPlan is a living document maintained under `.agent/PLANS.md`. A new session resumes from `Progress` (newest last); do not repeat the discovery recorded below.

## Purpose and observable outcome

Run the first GNAT-guided reduction (`aarnn-explorer`) on a real, whole-animal synaptic connectome: the *C. elegans* adult hermaphrodite, Cook et al. 2019 (302 neurons), driving the existing MuJoCo worm body. Report how many cells and synapses the search removes while behaviour is preserved, against the full-network baseline, with controls:

- (a) random reductions of the same number of cells, over several seeds;
- (b) degree-preserving shuffled connectomes;
- (c) optional: natural wiring variation between animals (Witvliet et al. 2021).

Observable outcome: `docs/connectome-explorer/celegans-gnat.md` with the numbers, the validation verdict, the control verdicts and the biological reading of the removed neuron classes; the contracts and the profile in the repository; every result reproducible from the commands below.

## Specification authority and traceability

- User brief (28 Nov 2026, delivered through the coordinating agent): tasks 1-5 and the compute constraints quoted in `Scope`.
- Explorer method and claim boundaries: `docs/connectome-explorer/{README,methods,functional-validation,drosophila}.md`. `drosophila.md` section 2 sets the real-data rules (exact dataset identity, licence, checksums, declared dynamics, bound I/O, contracts); section 3 gives the designed-fly comparison (4 of 143 hidden cells removed).
- Normative specification `docs/specifications/distributed-whole-brain-emulator-v1.1.md`: this is offline analysis on isolated copies. It touches no production path. Invariants relied on: INV-008 (deterministic replay within one model), INV-009 (lesions at a declared cold-start boundary), INV-012 (immutable project objects), INV-014 (one owner per synapse in a lowering mapping).

## Prerequisites and phase boundary

- `aarnn-explorer` is merged on `main` (PR 44, `b9647b7`). This plan does not change its execution internals (`crates/aarnn-explorer/src/{exec,worker,pipeline,optimise,lesion}.rs`); other agents are changing them.
- The worm network is generated, not committed: `network_celegans*.json` and `data/celegans/` are gitignored (dataset files are never committed).

## Scope

1. Import the real worm connectome into the explorer (native snapshot), recording dataset identity (Cook et al. 2019, DOI 10.1038/s41586-019-1352-7), checksums and licence status (none stated: research use only).
2. Functional contracts, each scored against the full-network baseline:
   - open loop: anterior touch, posterior touch and chemosensory conditions;
   - closed loop (MuJoCo worm): crawl speed, gait and touch(tap)-evoked reversal.
3. Explorer run: baseline, GNAT analyse, optimise (compact profile), locked validation, export, bundle verification.
4. Controls (a), (b) and, if time allows, (c).
5. Report: removed cells/synapses (vs 4 of 143 for the designed fly), validation, controls, removed classes and their biological redundancy (left/right pairs, multiple classes per type).

Constraints: local disk 91 % full (bound writes; large artefacts to `qc01:/home/srv-archive/`); heavy runs in `systemd-run --user --scope -p MemoryMax=16G -p MemorySwapMax=0`; `CARGO_BUILD_JOBS=6`; never `pkill -f`/`pgrep -f` with a pattern present in the same command line; rustfmt-clean; Rust for new tools; push the branch, no PR.

## Non-goals

- No claim of biological validity: contracts compare reduced networks with the full simulated network, not with the animal.
- No change to the explorer's execution internals, to `drosophila.md`, to the importer's defaults or to the runtime.
- No PR (CI is busy with a release).

## Repository orientation

Recorded 2026-11-28 22:15Z.

- Worktree `/home/pbisaacs/Developer/neuralmimicry/aarnn_rust/.claude/worktrees/agent-a34d55cf0c387785a`, branch `celegans-gnat` from `b40bc2a` (v0.1.44, after PR 44). Clean at start.
- Explorer: `crates/aarnn-explorer` (library + binary). Native snapshots import with `--format aarnn-snapshot`. Lowering (`lesion::lower`) removes rows/columns, the `topo.layers[0]` entries, `hidden_nodes` and per-cell `[[...]]` arrays, and **drops `runtime_state`**.
- Worm pipeline (verified):
  - importer `scripts/build_celegans_network_json.py` + `scripts/celegans_anatomy.py`; gap junctions from `data/celegans/herm_full_edgelist.csv` (present in the main checkout, 245 463 bytes);
  - the forward-crawling network is `target/qa/celegans-depth-study-forward-crawl/network_grafted.json` (sha256 `88dbec9b...`, main checkout): cell models of `build.json` (graded motor neurons and muscles, B-type stretch fields from the neuromuscular centroid, head unit) grafted onto the frozen anatomy `network_celegans_frozen_bbc5.json` by `scripts/qa/celegans_depth_study.py --cell-models-from`. Closed loop, 30 s lock-step: depth 0 crawls 2.01 L net (0.067 L/s), forward wave fraction 0.74, D/V muscle correlation -0.44, 4/7 metrics in the animal's range; depths 1-5: 1.97 L, D/V -0.04;
  - 302 hidden cells (all neurons), 48 sensory channels (24 exteroceptive + 24 bend), 96 muscle outputs;
  - `use_morphology = true`, `use_aarnn_delays = true`, `p_release_default = 0.72`; the morphology (4 076 routes, every route 1 step) lives in `runtime_state.morph`; release draws hash the morphology synapse index (`aarnn::plasticity::release_draw`).
- Closed loop: `scripts/run_sim.sh --sim mujoco --robots celegans=1 --lockstep --network-map ... --config-map ...` with `NM_AUTO_AARNN_DEPTH=0`, `NM_AER_REFERENCE_DATA_TIMEOUT_MS=60000`; uses `target/release/{aarnn_rust,tcp_aer_ipc_bridge}` and `target/debug/aarnn-mujoco` (override `NM_MUJOCO_BIN`). The habitat taps the plate every 15 s from 7.5 s (`scene.taps`, 40 m/s², 6 ms), which drives the touch receptor neurons through the vibration channels.
- Gait metrics: `scripts/qa/celegans_depth_study.py::mimicry` (undulation frequency, wavelength, forward wave fraction, curvature, D/V correlation, speed, reversals).

## Architecture and safety constraints

- Every explorer execution runs in a bounded worker process (`RAYON_NUM_THREADS = NM_SIM_PAR_MAX_WORKERS = 1`, systemd scope when available).
- New code is a Rust example in the explorer crate (`crates/aarnn-explorer/examples/celegans_gnat.rs`) that only calls public library functions; it does not modify the explorer's modules.
- Closed-loop runs are external to the explorer (as for the fly), one heavy job at a time per memory budget.

## Milestones

- M1 Study network: derive a snapshot on which lowering is exact and deterministic; verify the closed-loop crawl survives the change.
- M2 Contracts: open-loop suite (generated, calibrated) and closed-loop protocol.
- M3 Explorer run: import, baseline, analyse, optimise, validate, export, verify.
- M4 Closed-loop validation of the candidate.
- M5 Controls (a), (b), optional (c).
- M6 Biological interpretation and documentation; commit and push.

## Progress

- [x] `2026-11-28 22:15Z` Discovery: read AGENTS.md, PLANS.md, the explorer docs, the worm pipeline docs (`docs/lec-crow-delivery.md`), the explorer's exec/lesion/tasks/model code. Branch `celegans-gnat` created.
- [x] `2026-11-28 22:18Z` `CARGO_BUILD_JOBS=6 cargo build --locked --release -p aarnn-explorer` (worktree target, memory-capped scope): exit 0.
- [x] `2026-11-28 22:20Z` Recovered the forward-crawl importer recipe exactly (`target/celegans-gnat/build/repro_bbc.json` equals the study build in every matrix, net setting, type and metadata field). Found that it is an isolated circuit and that the chemical wiring is Busbice's, not Cook's (see Discoveries).
- [x] `2026-11-28 22:30Z` Found that the fly optimisations (`target/vx001d-explorer`, three runs) stopped at their proposal budget (100) with every one of the 100 proposals passing: "4 of 143" was a budget limit, not a functional limit.
- [x] `2026-11-28 22:55Z` Runtime, bridge and release adapter built in the worktree (`target/release/{aarnn_rust,tcp_aer_ipc_bridge,aarnn-mujoco}`); ARM64 `aarnn-explorer` and `celegans_gnat` built on qc00 and deployed to qc04/qc05.
- [x] `2026-11-28 22:54Z` Cook 2019 chemical connectome generated (3 638 neuron-to-neuron pairs, 20 589 contacts, 34 autapses; 928 neuromuscular pairs, 5 443 contacts onto 96 channels; pharyngeal-muscle, hypodermis and intestine targets excluded and counted) and imported whole (4 566 chemical edges, 268 inhibitory, 1 080 gap pairs).
- [x] `2026-11-28 23:15Z` Depth chosen (D-005); contract generated (D-006).
- [!] `2026-11-28 23:20-23:55Z` First two qc05 explorer runs discarded: the first failed `analyse` (D-008), the second ran on a network with index-ordered random kicks (D-009). Closed-loop runs on those networks also discarded; two were corrupted by editing their wrapper script while they ran (bash reads scripts incrementally): never edit a running script.
- [x] `2026-11-29 03:58Z` qc05 explorer pipeline on the noise-free network finished, every step rc 0: baseline passes its own contract; GNAT analysis (8.5 GNATs per trial, mean depth 3.5, max 17; 174 of 302 cells take part in no GNAT; threshold calibration `uncertain`, default threshold kept); screen: 262 of 302 cells individually dispensable, 40 individually essential; beam (width 1, budget 1500) evaluated 1 500 proposals over rounds 2-7 with 12 failures and was stopped by its budget; candidate `3514a8bb...` removes AVAL, AVAR, AVDR, AVEL, DVA, PVCR (302 -> 296 hidden, 5 892 -> 5 248 synapses); locked validation passed; bundle exported and reproduced in a clean process.
- [x] `2026-11-29 07:05Z` Coordinator: qc05 is about 99 % memory-requested and hosts the AARNN orchestrator and web UI, so no further heavy runs there; cap every run by Slurm `--mem` or `MemoryMax`, laptop runs at 12 GB or less. The qc05 pipeline had already finished; only results were copied off.
- [!] `2026-11-29 07:06Z` The greedy (qc00) and random-control (qc04) runs started over ssh inside `systemd-run --user --scope` died when the ssh session closed (user linger is off on those nodes, so the user manager stops with the last session). Resubmitted as Slurm jobs 4696 (greedy, 24 CPUs, 6 GB) and 4697 (random controls, 10 CPUs, 3 GB) on qc03, which had 38 idle CPUs and 34 GB free.
- [x] `2026-11-29 00:20Z` qc04 open-loop controls on the noise-free network, locked split: 3 shuffles fail all 7 tasks (29-31 % of criteria); 3 perturbations (+-2 % weights) pass all 7 (worst distance 0.31-0.50).
- [x] `2026-11-29 07:00Z` Closed-loop baseline and spread (D-010): full network and two +-2 % perturbations, 45 s each.
- [x] `2026-11-29 07:30Z` Closed loop of the explorer candidate: fails forward-time fraction (0.52 against 0.80).
- [x] `2026-11-29 07:35Z` Random 6-cell control (Slurm 4697, qc03): 5 of 10 pass open loop; closed loop seeds 1-3: 2 of 3 pass.
- [x] `2026-11-29 14:00Z` Greedy accumulation (Slurm 4696, qc03, 6.6 h, 3 675 evaluations): 105 cells, 2 420 synapses removed on the development split; locked split fails 1 criterion of `salt`; closed loop paralysed. Prefixes: 26 cells pass the closed loop and narrowly fail locked open loop (`touch_anterior`, 1.19x); 52 cells fail both.
- [x] `2026-11-29 15:00Z` Random 26 (1 of 10 open loop, 0 of 2 closed loop) and random 105 (0 of 10; 1 closed-loop run paralysed) controls; two shuffles in the closed loop (one paralysed, one crawls but fails 2 criteria). Neural probes of the full network, the explorer candidate and the greedy network.
- [x] `2026-11-29 15:10Z` Documentation `docs/connectome-explorer/celegans-gnat.md`; artefacts archived on `qc01:/home/srv-archive/connectomes/celegans-gnat/`. qc05 stopped answering at about 14:10 (no route to host), after this study's last use of it (results copied at 07:05); its full explorer project is not archived.
- [!] Control (c), natural variation (Witvliet 2021), not run (optional).
- [x] `2026-11-28 22:35Z` Building the closed-loop runtime (`--no-default-features --features engine_runtime,ui,robot_io`, no `cuda`: the closed loop never uses the GPU) locally, and the explorer for ARM64 on qc00 (`~/celegans-gnat`, 12 jobs, nice 10) to run the search on an idle qc node (this host's load average is 30-50 from other agents and clamscan).

## Validation and acceptance

- `cargo build --locked --release -p aarnn-explorer --example celegans_gnat`: clean, no warnings from the example.
- `cargo test --locked --release -p aarnn-explorer --example celegans_gnat`: 3 passed (name and muscle mapping, degree- and weight-preserving swaps, head-to-tail wave detection).
- `cargo fmt -p aarnn-explorer -- --check`: clean.
- Explorer pipeline (qc05, ARM64): every step exit 0; `verify-bundle`: `validated`, reproduces its validation.
- The gait report reproduces `celegans_depth_study.py::mimicry` on an existing trace exactly (kL 3.04, forward-wave fraction 0.74, 1.27 Hz, wavelength 1.61, D/V -0.439, speed 0.0671 L/s, 58.1 reversals/min).
- Order invariance without random kicks: two hidden orders agree to 9.3e-10 over 1 s (D-009).
- Not run: clippy (not in the pinned toolchain); explorer crate test suite (no explorer source changed).

## Rollout, compatibility and rollback

Documentation, a profile, task suites and an example tool only. Rollback is reverting the branch.

## Risks and mitigations

- Lowering drops `runtime_state`, so a lowered morphology network would regrow its morphology (different route indices, attenuation and release draws). Mitigation: see D-001.
- Machine contention (three `clamscan` processes, other agents' builds). Mitigation: bounded workers, Slurm/qc nodes if needed.

## Surprises & Discoveries

- The forward-crawl network's morphology gives every one of its 4 076 routes a 1-step delay at every depth.
- Stochastic release is a deterministic hash of (morphology synapse index, step), not of the run seed.
- **The project's worm network is not Cook 2019 wiring.** Its chemical synapses (3 126 neuron-to-neuron pairs, 563 neuromuscular pairs, max count 37) come from `celegans.py`, Busbice's 2014 GoPiGo connectome (an OpenWorm-era compilation); only the 1 080 gap-junction pairs come from Cook 2019. Against Cook 2019's chemical neuron-to-neuron pairs (3 638 among the same 300 neurons, max count 71) the Jaccard overlap is 0.44 (2 076 shared pairs, 1 050 Busbice-only, 1 562 Cook-only). Cook's per-pair counts are larger (median 3 against 1).
- **The forward-crawling network is not a whole connectome.** `target/qa/celegans-depth-study-forward-crawl/build.json` was built with `--isolate bbc-minimal --isolate-add SMD,RMD`: it keeps only the B/D motor circuit plus SMD/RMD on the muscles and removes 290 neuromuscular, 320 chemical and 171 electrical pairs. The full connectome with the same cell models never crawled forward in the earlier studies (net 0.3-0.45 L in 30 s, positive D/V correlation).
- The importer recipe of that build was recovered exactly (all matrices, net settings, types and metadata identical): `--motor-model graded --muscle-model graded --synaptic-gain 14 --nmj-gain 30 --proprio-gain 0.25 --b-proprioception stretch --b-field 0.35 --b-field-origin muscle --head-proprio-gain 0.15 --head-proprioception stretch --head-extent 0.45 --rmd-proprio-gain 0.15 --graded-release-hz 20 --muscle-tau 20 --tonic DB=1.5 --tonic VB=0` plus the isolation flags.
- Both `network.json` (the importer's template, sha256 `516166e1...`) and `data/celegans/` are gitignored local files.

## Decision Log

- **D-001 (2026-11-28) Study networks run without morphology.** `lesion::lower` drops `runtime_state`, which holds the frozen morphology; a lowered morphology network would regrow its routes (attenuation and the morphology-indexed release draws) for every candidate, so candidates would differ from the source by more than the removed cells. The study snapshot sets `use_morphology = false` and `use_aarnn_delays = false` (the explorer's `legacy-runner-stage-delay-v1` delay rule then holds exactly) and drops `runtime_state` and `procedural_reconstruction`, so the intact network is a cold start like every candidate. Consequence: the worm runs on the designed circuits' transmission path; the closed-loop behaviour is re-measured on this network rather than borrowed from earlier studies.
- **D-002 (2026-11-28) Wiring: Cook et al. 2019 chemical and electrical synapses.** The brief asks for the Cook 2019 hermaphrodite. The study builds its chemical layer from the same Cook edge list as the gap junctions (`celegans_gnat cook-connectome`), mapping body-wall muscles to `MDL/MDR/MVL/MVR01-24` and vulval muscles to `MVULVA`, with GABAergic neuromuscular synapses negative. The Busbice-wired network is reported as context only.
- **D-003 (2026-11-28) Whole connectome, no isolation.** No `--isolate`: every Cook synapse among the 302 neurons and onto the 96 muscles is kept. The cell models are the forward-crawl recipe's (graded motor neurons and muscles, B-type stretch fields from the neuromuscular centroid, head unit). Whether this network crawls is measured, not assumed.
- **D-005 (2026-11-28) AARNN depth 1.** 30 s closed-loop lock-step runs of the Cook study network: depth 0 is rigidly co-contracted (D/V muscle correlation +0.80, curvature kL 0.17, net 0.01 L, the hypersynchrony seen in earlier depth-0 worm studies); depth 1 moves (net 1.29 L, 0.043 L/s, mostly backward: backward 58 % of the time, forward 8 %), curvature kL 1.66, undulation 1.4 Hz, D/V +0.36. Depth 1 is the study depth. It also steps faster (1.8 ms against about 7 ms on qc05).
- **D-006 (2026-11-28) Open-loop contract `celegans-open-loop-v1`.** Seven 1 s conditions, each a fictive forward crawl (head-to-tail bend wave on the 24 proprioceptive channels) in the tonic habitat background (the full network's closed-loop sensor means), plus one stimulus at 300 ms: none (`crawl`), anterior touch, posterior touch, plate tap, odour left, odour right, salt. Every muscle's window mean (300-600 and 600-1000 ms; 200-1000 ms for `crawl`) within 10 % + 0.02 of the full network: 1 248 criteria, the fly's output-equivalence rule. Development seeds 1, 2; locked seeds 101-103; onset jitter 4 ms, background spike probability 0.002. Muscles are the network's only outputs, so the explorer cannot score reversal itself (an AVA/A-type state); the closed loop scores the behaviour.
- **D-007 (2026-11-28) Search on qc05.** One explorer evaluation of this contract costs about 180 s on one qc05 core (14 trials; about 11 s of each trial is the runner's import, which rebuilds the 302-cell morphology even with `use_morphology = false`, and 2 s is stepping). This host's load average is 30-50, so the explorer runs on the idle qc05 (ARM64, 38 cores) with 24 workers, from binaries built on qc00 from this branch (`aarnn-explorer` sha256 `aa4b746e...`).
- **D-008 (2026-11-28) Hidden layer reordered: spiking cells first, graded cells last.** The first `analyse` failed with `events must be sorted by (tick, micro, neuron, id)`: `exec::run_with` records a step's hidden spike events, then its graded spike-equivalent events, so a layer with interleaved spiking and graded cells (worm interneurons spike, its motor neurons are graded) yields unsorted events. The explorer's execution internals are out of scope here, so `celegans_gnat prepare` permutes the hidden layer (186 spiking, then 116 graded, each in source order) across every matrix, presence pattern, `topo.layers[0]` and `hidden_nodes`, and checks that every synapse keeps its identity and weight. Only floating-point summation order changes. The explorer defect is reported for its owners. The closed-loop baseline runs were restarted on the reordered network.
- **D-009 (2026-11-28) No random "synaptic energy" kicks (`aarnn_synaptic_energy_randomness = 0`).** The importer leaves 0.001: every step each hidden cell receives a 10 mV/ms kick with probability 0.001 (about 1 Hz per cell), drawn from `fastrand` in dense-index order (`runner.rs`, "Random spiking from initial synaptic energy"). Removing or reordering any cell therefore re-deals the kicks of every later cell. Evidence: the reordered and source-order networks (same model) diverged by 0.76 in muscle output within 50 ms (`celegans_gnat diverge`), and on the locked split the source-order network failed all 7 tasks against the reordered one (16 % of criteria over tolerance, worst 36x). With the kicks off the two orders agree to 9.3e-10 over 1 s (first difference at 980 ms): only floating-point order remains. The designed circuits also run with 0. The search, the controls and the closed-loop baseline were restarted on this network (sha256 `a5e5c401...`); the earlier runs are kept only as discarded evidence.
- **D-010 (2026-11-29 07:10Z, fixed before any candidate's closed-loop result) Closed-loop contract.** 45 s lock-step run in the habitat (plate taps at 7.5, 22.5 and 37.5 s), `celegans_gnat gait`. The closed loop is deterministic, so its spread is estimated from the full network with every weight scaled by 1 + 0.02 U(-1, 1) (seeds 1, 2). Full network: net 1.75 L (0.039 L/s), forward 80 % of the time, forward-wave fraction 0.95, D/V muscle correlation -0.17, undulation 1.2 Hz, curvature kL 1.65; perturbation seed 1: 2.05 L (+17 %), 77 %, 0.97, -0.18, 1.18 Hz, 1.68. A reduced network preserves the crawl when, relative to the full network: speed within +-35 %, forward-time fraction within +-0.15, forward-wave fraction within +-0.10, D/V correlation within +-0.15, undulation frequency and curvature within +-25 %. Tap responses are reported but not scored: the full network does not reverse after taps more often than it makes spontaneous backward excursions (1 of 3 taps; 58 % of 3 s windows away from taps contain one), so the habitat's taps do not test touch-evoked reversal in this model.
- **D-004 (2026-11-28) Weight unit `cook2019-total-matched-v1`.** Cook counts are about 2.5x Busbice's in total (20 589 against 8 341 neuron-to-neuron contacts). To keep the calibrated operating point in aggregate, `--weight-per-synapse` is set so the summed neuron-to-neuron weight equals the calibrated Busbice build's (8 341 / 37), and `--nmj-gain` so the summed neuromuscular drive does too. Per-synapse relative weights are Cook's.

## Outcomes & Retrospective

- **Explorer result.** The explorer's compact-profile search removed 6 of 302 cells (AVAL, AVAR, AVDR, AVEL, DVA, PVCR) and 644 synapses. Locked validation passed and the bundle reproduces. It stopped at its budget, like the designed fly's runs (4 of 143).
- **Closed loop.** The same candidate does not preserve the closed-loop crawl (backward time 32 % against 10 %). No GNAT candidate passes both the open-loop and the closed-loop tests. A random 6-cell set does.
- **The contract.** The open-loop muscle contract cleanly rejects degree-preserving shuffles and tolerates +-2 % weight noise. But it is not a behavioural proxy: in this model the AVA reversal command reaches no muscle within 1 s, and the imposed proprioceptive wave hides the closed loop's need to start the crawl itself.
- **Greedy and random.** The GNAT-ranked greedy accumulation shows how permissive the contract is (105 cells on the development split). Its first 26 cells keep the crawl, against 0 of 2 random 26-cell sets.
- **Infrastructure lessons.**
  - Lowering must not change anything but the removed cells: morphology, index-ordered noise, event order.
  - Never edit a running bash script.
  - On nodes without user linger, systemd user scopes started over ssh die with the session: use Slurm.
- **Next work.**
  - Contracts with neural read-outs, which need explorer support for hidden-cell measures.
  - A closed-loop task family inside the explorer.
  - Explorer fixes: event ordering for mixed spiking/graded layers; optionally preserving the morphology on lowering; a beam cost key that is not dominated by synapse count.
  - Control (c).
