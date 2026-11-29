# Sparse whole-brain execution for the connectome explorer

This ExecPlan is a living document maintained under `.agent/PLANS.md`. A new session resumes from `Progress` (newest last); do not repeat the discovery recorded below.

## Purpose and observable outcome

A whole adult-fly connectome (FlyWire FAFB, about 140 000 neurons and tens of millions of synapses, or BANC, about 160 000 neurons with the nerve cord) can be imported, executed and analysed by `aarnn-explorer`. Today it cannot: execution goes through the legacy `Runner`, whose dense single-layer matrices need about 8 bytes × H² each (about 157 GB per matrix at H = 140 000), so a whole-brain import is structural-only.

At the end of this plan:

1. `StableShardExecutor` (the deterministic complete-fabric reference) and a new indexed executor expose one read-only, zero-cost-when-absent observer seam that reports every committed transition in canonical commit order, tick closures and probe access to neuron state.
2. The explorer has a second execution backend, `stable-sparse`, that compiles an `aarnn-explorer-sparse-v1` topology into the stable topology model (`TopologyGenerationModel`) and plan (`CompiledExecutionPlan`) and runs it on the indexed executor through the same trial interface as `exec::run` / `exec::run_with` (open-loop frames, closed-loop callback, seeds, lesions and silencing, frozen plasticity), returning the same `RunOutput`. It is chosen automatically when the dense backend would exceed a memory threshold, or explicitly. Missing features are `Unsupported`, never substituted.
3. Memory and time scale with edges and events, not H²; measured on a synthetic random graph of about 140 000 neurons and up to 50 million edges.
4. On small networks the backends agree: exactly against the reference executor, and exactly against the dense `Runner` for the relay class of networks on which the two neuron models coincide; the model difference elsewhere is documented.
5. `doctor` reports the trace seam as supported; the explorer documentation records the measured scale limits.

## Specification authority and traceability

- Normative: `docs/specifications/distributed-whole-brain-emulator-v1.1.md`, sections 3.2-3.3 (logical tags, stages), 6.2 (event progression), 7 (closure, non-convergence), 8.1-8.3 (canonical order, fixed point, profiles), 9.2-9.5 (shard-owned state, dense indices as kernel detail, bounded memory).
- Explorer brief and plan: `docs/execplans/connectome-explorer.md` (the explorer is an offline, isolated analysis product; no production migration path is enabled).
- Invariants:
  - `INV-002`/`INV-003`/`INV-004`: every committed transition carries its synaptic logical tag; zero delay advances the microstep, positive delay the tick. The indexed executor uses the reference's `LogicalTag::advance`.
  - `INV-005`/`INV-006`: a tick is closed only when the complete local fabric holds no pending event at that tick; exhausting the per-tick event budget is reported as non-convergence, never quiescence.
  - `INV-007`: bounded queues reject admission atomically (`QueueFull`); nothing is dropped.
  - `INV-008`: canonical `(tag, stage, source, target, event)` order; serial and shard-count-independent results; observers cannot change results.
  - `INV-009`: weight changes (silencing) become visible only at a tick boundary.
  - `INV-014`: every synapse's terminal, weight, release and plasticity fields have one owner shard; split ownership is rejected as in the reference.

## Prerequisites and phase boundary

The stable executor family (`shard_executor`, `partial_shard_executor`, `stable_executor_*`) is a phase-4/5 reference contract that is compilable and tested but not the production default. This plan adds an indexed reference-equivalent executor and an observer seam; it changes no default runtime path, no checkpoint schema and no biological rule of the stable kernel. The explorer remains offline.

## Scope

- Root crate: observer seam (`src/execution_observer.rs`), seam on `StableShardExecutor`, parameterised construction (per-neuron thresholds, per-synapse weights), indexed executor (`src/sparse_shard_executor.rs`), scalability fixes in `topology_model.rs` that do not change results (iterative SCC, bulk maps, streaming digest, no quadratic component lookup), allocation-free child event ID derivation with the same output.
- Explorer: `stable-sparse` backend, backend selection on import, sparse lesions/silencing/lowering, `doctor`, docs, scale benchmark command.

## Non-goals

- No change to the stable kernel's biology (no leak, no graded cells, no plasticity rule): choosing a biologically meaningful model is a stop condition in `.agent/PLANS.md` (see D-SW-003).
- No checkpoint/restore of the indexed executor (explorer trials are cold starts).
- No distributed placement, transport or durability for the indexed executor.
- No GPU.

## Repository orientation

Recorded 2026-11-28.

- Worktree `/home/pbisaacs/Developer/neuralmimicry/aarnn_rust/.claude/worktrees/agent-a36ae066138d83b3b`, branch `worktree-agent-a36ae066138d83b3b`, from `main` at `b40bc2a` (0.1.44). Clean at start.
- Toolchain `rust-toolchain.toml` 1.92.0 (rustfmt; no clippy). Build target dir: the worktree's own `target/`.
- Packages: root `aarnn_rust` (`src/`), explorer `crates/aarnn-explorer` (library + binary, depends on the root with features `parallel`, `growth3d`, `morpho`).
- Stable executor family:
  - `src/authoritative_shard.rs`: `StableBiologicalState`, the stable reference kernel. Transition: `membrane += charge × FIXED_POINT_SCALE` (checked); fire when `tag >= refractory_until && membrane >= threshold`; reset to 0, `refractory_until = (tick + 1, 0)`, `adaptation += SCALE`. No leak, no time-driven update. A neuron fires at most once per tick.
  - `src/shard_executor.rs`: `StableShardExecutor`. Per event: clones the whole fabric for rollback, scans every synapse for incoming bookkeeping (`release_state += charge`, `plasticity_trace += SCALE` on every synapse into the target), filters every synapse for outgoing children, JSON payloads, keeps `admitted` (dedupe) and `committed` for life. Correct and bounded, but O(E) per event and O(total events) memory: a reference oracle, not a whole-brain engine.
  - Child event ID: `derive_child_event_id` = first 8 bytes of FNV-1a over the `StateDigestBuilder` framing of (microstep, parent, synapse, target, tick).
  - `src/topology_model.rs`: `TopologyGenerationModel` (BTreeMaps), `compile_execution_plan` (O(components²) component check; recursive Kosaraju SCC; JSON topology digest built in memory, about 3.5 GB at 50 M synapses).
- Explorer execution: `crates/aarnn-explorer/src/exec.rs` (`run`, `run_with`, dense `Runner`), `tasks.rs` (trials pass `&Value` snapshots), `worker.rs` (`prepare` = `from_native` + `lesion::apply` + `lesion::lower`), `pipeline.rs` (`import`, `baseline`, `analyse`, `experiment`, `validate`, `export`), `lesion.rs` (dense matrix edits), `optimise.rs`, `doctor.rs`.
- `model::from_sparse` compiles declared dynamics to dense matrices with no size check: a whole-brain document with dynamics would try to allocate H² vectors (discrepancy, fixed by backend selection).
- Commands: `cargo test -p aarnn-explorer`, `cargo test --test stable_shard_executor`, `cargo test --lib shard_executor`, `cargo build --all-features`, `cargo fmt --all --check`.

## Architecture and safety constraints

User-facing summary: `docs/connectome-explorer/architecture.md` ("Stable-sparse backend and the observer seam").

### Observer seam (`src/execution_observer.rs`)

- `StableExecutionObserver` with `transition_committed(&ObservedTransition)` and `tick_closed(tick, &dyn NeuronStateView)`. `ObservedTransition` is a `Copy` record of committed values (tag, stage, event, source, target, owner shard, route, charge, fired, membrane after, children emitted); nothing aliases executor state.
- Ordering: callbacks follow the executor's canonical commit order, so a record is independent of scheduling (INV-008). Only committed work is reported: `StableShardExecutor::step_observed` calls the observer after `step_one` succeeds, never for a rolled-back step; `SparseShardExecutor` calls it after the commit section of a transition.
- Ownership: callbacks receive values and `&` views only and return `()`. The executor remains the single writer (INV-014); an observer cannot alter or fail execution.
- Cost when absent: executors are generic over `O`; `NoObserver::OBSERVES_TRANSITIONS = false` compiles the record construction out. `step()`/`settle()` delegate to the observed forms with `NoObserver`.
- Bounded recording: `TransitionLog` counts what exceeds its capacity (INV-007).
- Probes: `tick_closed` hands a read-only `NeuronStateView`; the explorer reads probed membranes there.

### Indexed executor (`src/sparse_shard_executor.rs`)

- Built from the same `TopologyGenerationModel` + `CompiledExecutionPlan` and fixed-point parameters as the reference (`StableShardExecutor::from_topology_with_parameters`). Split ownership is rejected as in the reference; routes are validated once at construction.
- Dense indices in ascending stable-ID order (canonical order = dense order); CSR rows by source, ordered by (delay, target, synapse ID) so one firing touches one bucket per delay.
- Per-tag buckets, sorted by `(source, target, event)` before processing; zero-delay children go to the next microstep bucket, so a tag's events are fixed before it runs.
- Release/plasticity bookkeeping: one group per (target, owner shard); every synapse into a target receives the same increments in the reference, so the group values are exactly each synapse's values.
- Atomicity: arithmetic, tag-overflow and per-shard queue checks run before mutation; a failed transition stays pending and the executor is unchanged.
- Closure: `run_tick(t)` commits every event with tick `t` and then closes it; budget exhaustion returns `NonConvergence` with the unprocessed events pending (INV-006). Admission at a closed tick is rejected.
- Weight changes (`set_synapse_weight`) only at the next open tick boundary (INV-009); the kernel reads the weight when the presynaptic cell fires (emission time).
- Differences from the reference, outside the transition rule: no lifetime dedupe window/commit history (bounded memory), `ClosedTick` instead of `Duplicate` for retransmissions of committed inputs, child-ID collision detection limited to equal `(tag, source, target)`.

### Explorer backend (`crates/aarnn-explorer/src/stable_exec.rs`)

- Sparse documents declare `dynamics.stable` (`model = "stable-integrate-fire-v1"`, `charge_quantum`, thresholds). Weights and thresholds are rounded half-to-even to whole charge units. Sensory cells have threshold 1 unit and receive 1 unit per encoded spike, so each encoded spike fires its channel.
- Identity: numeric dataset IDs become `NeuronId`s directly; otherwise an FNV-1a hash (collision = error). Synapse IDs hash (pre, post, salt).
- Partition: `plan_virtual_shards` over the zero-delay components (8 shards by default); target-owner ownership.
- Trial driver: the dense protocol (2 ms frames, shared `FrameEncoder`, ticks 2f and 2f+1, 0.5 per output spike per tick), recording through the observer seam; events carry true superdense microsteps.
- Selection: `--backend auto|dense|stable-sparse` on import; `auto` keeps dense up to `DENSE_AUTO_MAX_SLOTS` = 2^26 matrix slots (about 8000 hidden cells) and otherwise uses stable-sparse when declared; `dense` above the limit is a `Budget` error before allocation.
- Lesions/silencing/lowering edit the sparse document (`lesion::apply`, `lower`, `cost`, `inert_cells` dispatch on the object). Export of stable-sparse candidates is `Unsupported` (bundles carry native snapshots).

## Milestones

| Milestone | Behaviour at the end | Gate |
|---|---|---|
| SW-1 | Observer seam on `StableShardExecutor`; parameterised construction | root unit + integration tests; existing stable-executor tests unchanged |
| SW-2 | Topology model/plan compile at whole-brain size without quadratic or recursive steps; same results | equality tests against the previous algorithms |
| SW-3 | Indexed `SparseShardExecutor`, bit-equivalent to the reference | randomised equivalence tests (events, spikes, neuron and synapse state) |
| SW-4 | Explorer `stable-sparse` backend: import selection, trials, lesions, silencing, GNAT capture | explorer tests; equivalence with the reference-driven backend and with the dense runner on relay networks |
| SW-5 | Scale evidence at about 140 000 neurons and up to 50 M edges | `aarnn-explorer bench-stable` under a memory-capped scope; numbers below |
| SW-6 | Doctor and docs | doctor output; docs updated |

## Progress

- [x] `2026-11-28 10:05Z` Discovery recorded above; plan created.
- [x] `2026-11-28 10:40Z` SW-1: `src/execution_observer.rs`; `StableShardExecutor::{step_observed, settle_observed, next_pending_tag, from_topology_with_parameters}`; `NeuronStateView` for the reference. `cargo test --lib --release -- shard_executor:: execution_observer::` passed (13 tests, including `observer_reports_committed_transitions_in_order_without_changing_results` and `rolled_back_transition_is_never_observed`).
- [x] `2026-11-28 10:55Z` SW-2: iterative SCC partition, bulk-built maps, streamed topology/plan digests, keyed `route_for_synapse`, set lookup for planned components, allocation-free `child_event_id_raw` (same output). `cargo test --lib --release -- topology_model:: deterministic::tests::streaming shard_executor::`: 20 passed, including equality with the previous recursive partition (40 random graphs), a 200 000-cell zero-delay cycle, digest equality and the builder oracle for child IDs (2000 random inputs).
- [x] `2026-11-28 11:30Z` SW-3 code: `src/sparse_shard_executor.rs`; `tests/sparse_shard_executor.rs` (randomised equivalence over 120 seeds × 3 partitions/ownership rules, queue-bound failure equivalence, admission, settling budget, boundary weight changes). The root binary (`src/main.rs`) declares its own module tree and needed `mod execution_observer`.
- [x] `2026-11-28 12:40Z` SW-4 code: explorer `stable_exec`, `model::{StableKernelDecl, BackendChoice, ExecBackend, from_sparse_select, stable_source, topology_of_executable}`, `exec::{Prepared, prepare, FrameEncoder}`, sparse `lesion::{apply, lower, cost, inert_cells}`, worker dispatch, `import --backend`, doctor; `bench-stable` command. Explorer builds without warnings in touched files.
- [x] `2026-11-28 12:50Z` `bench-stable --neurons 20000 --edges 1000000 --ticks 10` (smoke): executor 29.8 MiB (31 B/synapse), peak RSS 383 MiB, 1.85 ms/tick at 8100 transitions/tick (228 ns/transition), compile 3.7 s.
- [x] `2026-11-28 23:50Z` The relay comparison with the dense runner first failed on 2 ms-spaced inputs; the cause was measured (S-SW-002) and the asserted band is inputs at least 50 ms apart. A shard-reporting difference on queue-bound errors was fixed (S-SW-003).
- [x] `2026-11-29 00:38Z` SW-5 scale series at 140 000 cells, 5/10/20/35/50 M edges (`scratchpad/run_bench.sh`, each `systemd-run --user --scope -p MemoryMax=24G -p MemorySwapMax=0`; the host was shared at load average about 50 and had about 27 GB available, so the cap was set below 40G). Peak RSS 1.8/3.6/7.1/12.4/17.3 GB; executor 152/293/575/1002/1421 MiB (29.8-31.9 B/synapse); 33/53/239/206/261 ms/tick wall at 40 k-385 k transitions/tick. These ran locally before the user's later 12 GB local limit (2026-11-29); no later run exceeded it.
- [x] `2026-11-29 07:29Z` Child-identity prefix caching (same IDs; oracle test) and CPU-time reporting; final-code runs at 5 M and 20 M edges capped at 12 GB with more than 30 GB free: 21.0/86.5 ms/tick wall, 21.1/86.0 ms CPU, 522/552 ns CPU per transition; compile 21.7/136 s CPU. The 35 M/50 M points were not repeated: the qc cluster nodes are aarch64 (a separate full build) and memory is already linear and measured.
- [x] `2026-11-29 07:35Z` Tests on the final code: `cargo test --release --lib -- shard_executor:: topology_model:: execution_observer:: deterministic::tests::streaming` 20 passed; `cargo test --release --test sparse_shard_executor` 7 passed; `cargo test --release -p aarnn-explorer --test stable_backend --test stable_pipeline` 5 + 1 passed.
- [x] `2026-11-29 08:05Z` Under `systemd-run --user --scope -p MemoryMax=12G`: the existing stable-executor family (`cargo test --release --test {stable_shard_executor, partial_shard_executor, managed_partial_shard_runtime, checkpoint_transfer, stable_shard_transport, migration_transfer, brain_migration_session, causal_grpc, phase2_to_phase8_gate, hierarchical_sharding, ...}`) all passed; `cargo test --release -p aarnn-explorer` all passed (lib 32, demo_contract 4, explorer_e2e 1 in 402 s, units 7, gen suites 2 + 2, stable_backend 5, stable_pipeline 1, write_fixture 1). The e2e demo asserts the dense outcomes, so the dense path is unchanged.
- [x] `2026-11-29 08:25Z` `cargo build --all-features` passed (dev, 7 min 36 s; warnings only in pre-existing files). `cargo test --all-features --test {managed_stable_executor, live_migration_registration, stable_runtime_bootstrap, placement_automation}`: 9 + 5 + 8 + 4 passed. rustfmt is clean on every touched file. Branch pushed without a pull request; the CI runner is shared with the release pipeline.

## Validation and acceptance

| Requirement | Evidence |
|---|---|
| Observer seam; determinism; single owner; zero cost | `shard_executor::tests::{observer_reports_committed_transitions_in_order_without_changing_results, rolled_back_transition_is_never_observed}`; `tests/sparse_shard_executor.rs::observation_and_partition_do_not_change_results`; `NoObserver::OBSERVES_TRANSITIONS = false` (compile-time constant guard) |
| Indexed executor equals the reference | `tests/sparse_shard_executor.rs::indexed_executor_matches_the_reference_on_random_networks` (120 seeds × {1 shard, 3 shards, source-owner plan}: identical committed transitions, neuron and synapse state, pending counts), `queue_bound_fails_at_the_same_transition_and_rolls_it_back`, `settling_budget_is_non_convergence_and_keeps_work_pending`, `weight_change_is_visible_from_its_boundary_tick`, `external_admission_is_idempotent_bounded_and_tick_fenced` |
| Plan compilation unchanged | `topology_model::tests::*` (recursive-oracle partition, 200 000-cell zero-delay cycle, digest and route equality, error order) |
| Explorer backend, same trial interface | `crates/aarnn-explorer/tests/stable_backend.rs` (reference engine trial for trial over 40 random networks; partition, recording and probes do not change outputs; selection and refusals; lesions, silencing, lowering, cost) and `stable_pipeline.rs` (import, baseline, analyse, experiment, optimise, validate through workers) |
| Equivalence with the dense path | `stable_backend.rs::relay_networks_match_the_dense_runner`: exact output equality, open and closed loop, for relay networks with inputs at least 50 ms apart (S-SW-002 documents the measured tolerance and its cause) |
| Scale | SW-5 entries above; `docs/connectome-explorer/drosophila.md` "Scale limits" |

Commands: see Progress. Full suites run at hand-off are recorded in the last Progress entries.

## Rollout, compatibility and rollback

- Additive: a new root module, a new explorer backend, new optional fields with serde defaults. Dense results and job keys are unchanged (`SEMANTICS_VERSION` not bumped because no dense computation changes).
- Rollback: drop the new modules and the backend dispatch; existing sources keep working.

## Risks and mitigations

- Equivalence drift between the indexed and reference executors: randomised equivalence tests over seeds, shard counts and delay mixes.
- Memory at 50 M edges: topology model + plan + executor measured under `systemd-run --user --scope -p MemoryMax=40G -p MemorySwapMax=0`.

## Surprises & Discoveries

- S-SW-001: the stable kernel evaluates the threshold after each event, so same-tag excitation and inhibition are order-dependent (canonical order by source ID). The dense runner sums currents per step. The two backends therefore coincide only on networks where every input is suprathreshold and inhibition never meets excitation in the same tag (relay class).
- S-SW-002 (measured 2026-11-28, relay chains S→H→H→O with the stage delays, AARNN `exact_spiking` relays at weight 16 against stable threshold 8 × quantum 4):
  - an isolated pulse gives the same spike ticks on both backends (dense S 10, H 10, H 11, O 11; stable S (10,0), H (10,1), H (11,0), O (11,1));
  - regular pulse trains give equal outputs tick for tick from 25 frames (50 ms) apart;
  - at 8-20 frames apart the spike counts are equal, but spikes shift by a tick;
  - below 8 frames the dense relay drops spikes: for example 13.5 against 60 output spikes per 120 frames at 1-frame spacing;
  - with random 8-25-frame gaps a dense relay occasionally drops a spike (23 against 24).

  Cause: the Izhikevich recovery variable stays elevated for about 50 ms after a spike, lengthening the relay's latency, whereas the stable kernel is refractory for one tick. The asserted equivalence (`crates/aarnn-explorer/tests/stable_backend.rs::relay_networks_match_the_dense_runner`) is therefore exact output equality for inputs at least 50 ms apart per channel, open and closed loop. Closer inputs differ by model, as designed.
- S-SW-003: the reference reports `QueueFull` for the first child, in its admission order (owner shard, then synapse ID), that finds its queue full. The indexed executor first reported the first overflowing shard in its own row order. It now replays the reference order on the failure path, which keeps the hot path unchanged (`queue_bound_fails_at_the_same_transition_and_rolls_it_back`).

## Decision Log

- D-SW-001 (2026-11-28) Add an indexed executor instead of rewriting `StableShardExecutor`. The reference's per-event fabric clone, O(E) scans and lifetime dedupe/commit retention are part of its checkpoint contract and of every dependent test; replacing them would change checkpoint contents. The indexed executor reproduces the reference transition semantics and is proven equivalent on small networks.
- D-SW-002 (2026-11-28) The explorer's stable backend executes the stable reference kernel only when the source declares stable parameters (`dynamics.stable`). AARNN `cell_types` are never mapped onto it: that would be a silent substitute model.
- D-SW-003 (2026-11-28) No new neuron model (leak, graded release, conductances) is added to the stable kernel. That is a biologically meaningful numerical decision not settled by the specification; it is recorded as the main open decision for scientific whole-brain use.

## Outcomes & Retrospective

- **Delivered.**
  - A read-only observer seam on both stable executors.
  - An indexed stable executor, proven equivalent to the reference on randomised networks.
  - Whole-brain-size plan compilation without recursion, quadratic steps or gigabyte digests.
  - The explorer's stable-sparse backend: backend selection, lesions, silencing, lowering, GNAT capture, optimisation and validation.
  - Scale evidence to 140 000 cells and 50 M edges: 17.3 GB peak and 1.4 GiB resident.
- **Not delivered or open.**
  - The stable kernel is a non-leaky integrate-and-fire placeholder. A scientifically meaningful whole-fly run needs a versioned kernel with leak and synaptic dynamics (D-SW-003): a model decision for the user.
  - Gap junctions, plasticity and neuromodulation at scale are unsupported.
  - Export of stable-sparse candidates is unsupported.
  - Execution is single-threaded. Within a tag, events to different targets commute, so shard-parallel processing with a canonical merge is the natural next step.
  - Compilation takes minutes at 50 M edges, and the JSON import holds the whole document in memory.
- **Lesson.** Equivalence with the dense runner is a property of the input regime as well as of the topology: the Izhikevich relay's recovery variable sets a 50 ms floor for exact agreement.
