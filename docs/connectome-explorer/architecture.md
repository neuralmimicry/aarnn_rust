# Architecture

## Package and dependency direction

```text
aarnn_rust (root library: Runner, NetworkConfig, ...)
   ^
   |  path dependency, features parallel + growth3d + morpho
crates/aarnn-explorer (library + binary `aarnn-explorer`)
```

The root crate does not depend on the explorer. Installing the explorer changed no root source file: lesions are applied to snapshot JSON, and transient silencing uses the runner's public weight matrices. The workspace gained one member (`Cargo.toml` `members`), and `default-members` is unchanged. The stable-sparse backend later added two root modules, `execution_observer` and `sparse_shard_executor`, and an observer seam on `StableShardExecutor` (see below); none of them changes a default runtime path.

| Module | Responsibility |
|---|---|
| `store` | Project directory, content-addressed immutable objects, atomic publication, index, aliases, job journal |
| `config` | Validated TOML profile (unknown fields rejected, ranges, resource consistency) |
| `model` | Scientific topology from native snapshots and the sparse interchange; sparse-to-native compiler |
| `exec` | Backend dispatch (`prepare`); the only code that steps `aarnn_rust::runner::Runner`; shared deterministic encoder; event recording; silencing |
| `stable_exec` | The stable-sparse backend: compiles a sparse document into the stable topology model and plan and runs trials on `SparseShardExecutor` |
| `bench` | `bench-stable`: scale evidence on a seeded random sparse graph |
| `tasks` | Task suites, trial distributions, measures, oracles, closed-loop heading plant |
| `capture` | Trace segments and manifests, verification, bounded live observer |
| `gnat`, `motifs` | Reference + indexed GNAT construction, calibration, sensitivity, depth; analogous subthreads |
| `lesion` | Interventions on isolated copies, physical lowering, inert-cell rule, cost model |
| `worker` | Child-process protocol, environment and thread bounds, deadlines, OS enforcement |
| `pipeline` | Controller commands: import, baseline, analyse, experiment, validate, export, verify, demo |
| `optimise` | Deterministic beam search, Pareto frontier, resilience campaigns |
| `stats` | Exact one-sided Clopper-Pearson bounds, Bonferroni |
| `web` (feature `web-ui`) | Loopback UI and `/api/explorer/v1` job API |
| `slurm`, `jobs`, `doctor` | Optional cluster launcher, journal reconciliation, capability report |

## Processes

- **Controller.** The CLI or the UI server schedules work and analyses results. It never steps a network itself.
- **Workers.** Every experiment, including baselines, captures, lesions, candidate evaluations and bundle verification, runs in a child process: `aarnn-explorer worker --job job.json --out result.json`.
- **Per-worker guarantees.** Each worker:
  - builds its own `Runner` from an immutable project object and checks that object's sha256 before and after the run;
  - starts from a cleared environment, keeping only PATH, HOME, LANG, LD_LIBRARY_PATH and the XDG/DBus session needed by `systemd-run`, so it inherits no credentials or peripheral, AER, robot or federation settings;
  - is bounded by `RAYON_NUM_THREADS = NM_SIM_PAR_MAX_WORKERS = threads_per_worker`, `OPENBLAS_NUM_THREADS = OMP_NUM_THREADS = 1` and `NM_DISABLE_OPENCL = 1`;
  - runs in its own process group, which is killed at the wall deadline or on cancellation;
  - runs under `systemd-run --user --scope` with MemoryMax, CPUQuota and TasksMax when available (reported `enforced`), and otherwise under internal admission limits only (`advisory`).
- **Concurrency.** At most `max_worker_processes` workers run at once. Results are collected in submission order, so search decisions do not depend on completion order.
- **Idempotence.** A job id is the hash of its full specification, and a completed job is reused rather than re-run.

## Model reuse and execution protocol

`exec::run_with` follows the embodiment client's protocol:

1. import the network JSON into `Runner::new(.., NeuronModel::Aarnn, Learning::Aarnn)` and seed `runner.rng`;
2. take 2 ms frames, each a phase-accumulator encoding of sensor values in [0, 1];
3. call `step_sync(1.0, frame)`, then a zero frame;
4. read the outputs as graded activation, or spikes for spiking cells.

Closed-loop tasks compute each frame's sensors from the previous frame's outputs.

## Stable-sparse backend and the observer seam

The dense backend stores single-layer matrices of 8 bytes × H² each, which is about 157 GB per matrix for a 140 000-cell fly brain. The stable-sparse backend instead runs the repository's stable reference kernel on an indexed executor whose memory and time scale with synapses and committed events.

**Which network it runs.** A sparse document runs on this backend only when it declares `dynamics.stable` (data-formats.md). The kernel is `aarnn_rust::authoritative_shard`'s stable reference kernel (`stable-integrate-fire-v1`):

- a non-leaky fixed-point integrate-and-fire cell;
- the threshold is checked after each event, in canonical `(tag, source, target, event)` order;
- after firing, the cell resets to 0 and is refractory until the next tick.

The document's AARNN `cell_types` are never mapped onto it; the dense backend executes those. The backend has no leak, graded release, gap junctions, plasticity, neuromodulation or growth. Documents that need them are refused with `unsupported`; they never run on a substitute.

**Path of a trial.**

1. `stable_exec::StableProgram::compile` builds the stable `TopologyGenerationModel` (stable IDs, declared delays) and a `CompiledExecutionPlan`:
   - zero-delay components are assigned to virtual shards;
   - the target shard owns the terminal, weight, release and plasticity fields of every synapse (INV-014);
   - it then builds `SparseShardExecutor` from them.
2. Each trial clones the cold executor, which shares the immutable compiled graph.
3. The trial runs the dense protocol:
   - the same `FrameEncoder` (phase accumulator and background noise);
   - tick 2f receives the encoded spikes as external inputs to the sensory cells, and tick 2f + 1 receives none;
   - each tick is closed with `run_tick`;
   - every output spike in a tick adds 0.5 to the frame's value.
4. The result is the same `RunOutput`. GNAT capture, interventions, evaluation, optimisation and validation therefore run unchanged. Recorded events carry true superdense microsteps: a zero-delay edge advances the microstep.

**Interventions.**

- Masks and parameter changes write explicit weights into the sparse document.
- Lowering removes neurons and edges from the document.
- Silencing sets the cell's outgoing weights to zero at the window's first tick boundary and restores them at its last. The stable kernel reads a weight when the presynaptic cell fires, so a spike fired inside the window carries no charge, and one fired just before it is still delivered. The dense runner reads weights at delivery, so the two backends differ by one synaptic delay at the window edges.

**Selection.** `import --backend auto|dense|stable-sparse` chooses the backend:

- `auto` keeps the dense runner up to `DENSE_AUTO_MAX_SLOTS` (2^26 matrix slots, about 8000 hidden cells);
- above that, `auto` uses stable-sparse when it is declared, and otherwise imports the network structural-only, with the reason recorded;
- `--backend dense` above the limit is a `budget` error raised before any allocation.

The source record stores `backend`.

**The observer seam** (`aarnn_rust::execution_observer`) is the only way the backend records activity:

| Property | Mechanism |
|---|---|
| Reports committed work only | `transition_committed` is called once per committed transition, after the executor applied it and admitted its children; a rolled-back transition is never reported |
| Deterministic (INV-008) | callbacks follow canonical commit order; the record is independent of scheduling and of the number of virtual shards |
| Single owner (INV-014) | observers receive copies (`ObservedTransition`) and read-only `NeuronStateView` probes; they return nothing and cannot write state |
| Tick closure (INV-005) | `tick_closed(t)` is called only when the complete fabric holds no event at or before `t` and admits none |
| Zero cost when absent | executors are generic over the observer; `NoObserver` compiles the record construction out |
| No silent loss (INV-007) | `TransitionLog` is bounded and counts what it could not keep |

`StableShardExecutor` (the complete-fabric reference) has the same seam (`step_observed`, `settle_observed`). Tests prove that `SparseShardExecutor` reproduces it transition for transition, both in the root crate and through the explorer's trial driver.

## Capability table

| Capability | State | Notes |
|---|---|---|
| Native single-layer snapshots (designed circuits, imported connectomes) | supported | `declared-cold-start` |
| Multi-layer snapshots | unsupported | structural import refused with a precise message |
| Sparse interchange, structural | supported | `structural-only` |
| Sparse interchange with declared dynamics | supported | compiled to a native snapshot; `declared-cold-start` |
| Exact resume of a running brain | unsupported | the legacy runner does not persist every transient (graded output phase, STP release history, neuromodulator EMAs) |
| Trace capture, legacy Runner | supported | complete; spikes, plus graded spike-equivalents when enabled |
| Trace capture, stable executors | supported | `aarnn_rust::execution_observer` seam on `StableShardExecutor` and `SparseShardExecutor` |
| Sparse interchange with `dynamics.stable` | supported | stable-sparse backend; `declared-cold-start`; scales with synapses |
| Stable-sparse: leak, graded release, gap junctions, plasticity, neuromodulation, growth | unsupported | not in the stable reference kernel; refused, never substituted |
| Stable-sparse candidate export | unsupported | bundles carry native runner snapshots |
| Trace capture, accelerators | unsupported | rejected before a scientific run |
| Live observation | supported (library) | bounded queue with gap accounting |
| Closed loop, authored heading plant | supported | synthetic task environment |
| Closed loop, MuJoCo bodies | external | through `run_sim.sh` / `aarnn-mujoco` (see drosophila.md) |
| GPU / OpenCL / CUDA / FPAA | not admitted | the explorer never competes for accelerators |
| Slurm launcher | optional | render/submit/status/cancel; submission only on explicit invocation |
