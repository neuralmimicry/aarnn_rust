# FPAA orchestrator: adaptive use of the Pi.Ka FPAAs by growing AARNN networks

This is a living ExecPlan maintained under `.agent/PLANS.md`. Keep `Progress`, `Surprises & Discoveries`, `Decision Log` and `Outcomes & Retrospective` current as work proceeds.

## Purpose and observable outcome

The owner's directive (5 Dec 2026): "AARNN to FPAA should be an intelligent interactive constantly evolving decisions of how to use the FPAA to optimise the aarnn networks being grown/supported. Include intelligent kernel selection and dynamic kernel evolution to optimise throughout."

When this plan is complete:

- **Activity in.** A running AARNN network streams per-layer activity to an orchestrator on its own thread, which never blocks the simulation.
- **Kernel catalogue.** The orchestrator keeps a catalogue of kernels with honest availability:
  - software kernels;
  - the FPAA rhythm kernel measured on the Pi.Ka;
  - the seven AARNN FPAA kernels in `fpaa/okika`.
- **Kernel selection.**
  - For each layer the orchestrator reads a demand from its activity: a coherent rhythm, silence, saturation, or incoherent activity.
  - It applies hard constraints first: the kernel is available, its fidelity is within tolerance, and a free CAB exists on a healthy chip.
  - It then filters to the Pareto front and chooses with Thompson sampling.
  - Hysteresis and a minimum dwell stop it thrashing.
- **Kernel evolution.**
  - A noise-aware (1+1) evolution strategy evolves the parameters of every active kernel.
  - An elite archive per context lets grown or new layers start from the best known settings.
- **Hardware output in.** The network receives FPAA output only as deterministic field events, tagged with logical time, carrying the frequency the hardware was **measured** to produce. A replay that admits the same events reproduces the run without the hardware.
- **Decision log.** Every decision is logged as JSONL and the applied events are logged for replay, so selection and evolution can be audited and reproduced.

## Specification authority and traceability

From `docs/specifications/distributed-whole-brain-emulator-v1.1.md`:

| Invariant | Requirement | How this plan meets it |
|---|---|---|
| INV-002 | Events carry logical time, never arrival time. | Commands carry `effective_tick` and `staleness_ticks`. A late command is applied at the next boundary, never in the past, and the applied tick is recorded. |
| INV-008 | Deterministic replay is independent of scheduling. | The applied-event log is the replay source; the hardware is never consulted on replay. |
| INV-015 | Admitted peripheral samples keep capture time and uncertainty. | FPAA measurements carry `measured_hz`, `uncertainty_hz` and the measuring tick (as staleness). |
| INV-017 | Peripheral access is explicit and revocable. | Opt-in: build feature `fpaa-orchestrator` plus the runtime variable `AARNN_FPAA_ORCHESTRATOR`. Only `pika serve`'s status, rhythm/band and measure ops are used. |

Field events live in `src/field_events.rs`. This plan adds three additive kinds, `LayerRhythmAmplitude`, `LayerRhythmFrequencyHz` and `LayerRhythmPhase`. They are layer-scope only, `Replace` only, and bounded.

## Prerequisites and phase boundary

- aarnn_rust #69 (merged as 89180ab): Pi.Ka programming and `pika serve`.
- aarnn_rust #70: real-time rhythms, capacitor calibration, `PikaClient` and the `rhythm`/`band` serve ops. The orchestrator crate builds on #70's client.
- No distributed-phase gate is bypassed. The orchestrator drives only a local runner's layer fields. Component and shard scopes stay rejected, as for every field kind.
- The superdense executor does not consult the runner's field source. Its events go through `SuperdenseController::schedule_field_event`.

## Scope and explicit non-goals

In scope:

- The crate `crates/aarnn-fpaa-orchestrator`: telemetry, catalogue, selection, evolution, board abstraction (pika serve and simulated), threaded runtime, decision log, and CLI (`catalogue`, `simulate`, `hil`).
- The runner seam: layer-rhythm field kinds, `LayerRhythm` state (persisted in snapshots), the per-layer sinusoidal drive, and the `LayerFieldSource` hook on direct `step()`.
- `src/fpaa_link.rs` (feature `fpaa-orchestrator`): the orchestrator adapter, the replay source and environment configuration, attached at the CLI, engine and UI runner start.
- `examples/fpaa_orchestrator_loop.rs`: the closed-loop probe with arms off / software / sim / pika / replay / fixed.

Non-goals:

- Decoding CAB routing (banks 01/02). Until routing is decoded the seven AARNN FPAA kernels cannot be built without vendor tools, so they stay `Unavailable` with that reason.
- Spike transport through FPAA IO pads. IO5 lines are never driven.
- Any change to default behaviour without the feature and the environment setting.

## Repository orientation

- **Workspace root:** `aarnn_rust`, a Cargo workspace with `default-members = ["."]`. The new crate is a member, not a default member.
- **Runner** (`src/runner.rs`):
  - `Runner::step` and `step_at`; `apply_field_event`.
  - `SnapshotRuntimeState`, serialised with serde; new fields use `#[serde(default)]`.
  - The layer drive is applied in the input phase, before the layer-0 current.
  - The `LayerFieldSource` trait and the attach/detach methods.
- **Superdense executor** (`src/superdense.rs`): field events are applied before the same tick's spike decision.
- **Existing FPAA routing** (`src/fpaa.rs`):
  - `FpaaKernel` covers the seven kernels, routed Software or Fpaa; `startup_probe` queries `pika serve`'s status.
  - The manifests are in `fpaa/okika/*.okika.json`. Their `.ahf` files do not exist.
- **Pi.Ka** (`crates/aarnn-an231`): `client.rs` (PikaClient), `cam.rs`, `control.rs`, `service.rs`.
- **AMES** (`crates/aarnn-ames`): `fpaa_resource_model.rs` (measured facts) and `rhythm_hil.rs`.
- **CI** (`.github/workflows/build-and-release.yml`):
  - The library tests run `--all-features --lib`, which covers `growth3d`, `superdense_executor` and `fpaa-orchestrator`.
  - Per-crate steps exist for aarnn-ames, aarnn-an231 and aarnn-fpaa-orchestrator.

## Architecture and safety constraints

```
Runner::step (sim thread)
  before work: source.due_events(tick, t_ms) -> apply_field_event (validated)
  after commit: source.observe(tick, t_ms, dt, spikes per layer, cells per layer)
OrchestratorFieldSource (fpaa_link)
  observe -> ActivityFrame -> handle.offer (try_send; drops counted)
  due_events -> handle.drain_commands -> pending by effective tick -> FieldEvents
             -> applied-event log (JSONL; tick actually applied, planned tick, source)
Orchestrator thread (crate)
  telemetry -> demand -> selection (constraints, Pareto, Thompson, hysteresis) -> CAB allocation
  -> board.set_rhythm / board.measure (PikaServeBoard | SimulatedBoard)
  -> evolution ((1+1)-ES, 1/5 rule, noise-aware accept, elite archive)
  -> Command::SetLayerRhythm{freq_hz = measured_hz for FPAA} | ClearLayerRhythm
```

Safety:

- Hardware calls happen only on the orchestrator thread. A panic or board error is contained there: the worker clears the layers it drove and records `last_error`, and the simulation continues.
- Only `pika serve` ops `status`, `rhythm`, `band` (with `AARNN_FPAA_ALLOW_BAND=1` only) and `measure` are used, and only on CABs the catalogue marks as oscillators. Routing banks and bank 00 are never written; IO5 is never driven. The orchestrator backs off when the board reports `needs_heal` or not ready.
- The network receives measured, not requested, frequencies.

## Milestones

1. **Runner seam:** field kinds, `LayerRhythm`, drive, snapshot and the `LayerFieldSource` hook.
   - Proof: `cargo test --features superdense_executor,growth3d --lib -- layer_`.
2. **Orchestrator core with the simulated board:** deterministic decisions.
   - Proof: `cargo test -p aarnn-fpaa-orchestrator`.
   - Proof: `fpaa-orchestrator simulate` over at least 5 seeds.
3. **HIL on crowpi2** once #70's `rhythm` op is deployed.
   - Proof: `fpaa-orchestrator hil`, and the probe's `pika` arm through an SSH tunnel.
4. **Runner wiring and closed loop on a real AARNN network.**
   - Proof: `fpaa_link` tests (live→replay bit-exact) and the probe arms.

## Progress

- [x] `2026-12-05 09:00Z` Milestone 1 field kinds, state, drive and snapshot. Five tests:
  - field validation;
  - drive purity;
  - superdense application;
  - snapshot round-trip, including older snapshots;
  - drive reaches the membrane.
- [x] `2026-12-05 09:10Z` Runner hook `LayerFieldSource`. Test `layer_field_source_events_apply_at_their_tick_and_ticks_are_reported`.
- [x] `2026-12-05 09:20Z` Milestone 2 crate. 33 unit + 2 integration tests; clippy clean with `-D warnings`. In `simulate` (4 layers × 240 s × 8 seeds), evolution beats the select-only control on every seed: mean +0.110, sd 0.068.
- [x] `2026-12-05 09:40Z` Milestone 4 wiring:
  - Feature `fpaa-orchestrator` and `src/fpaa_link.rs`.
  - Attached at CLI `run_continuous`, `RunnerEngine::new` and the UI `App` start. The source moves to a rebuilt runner.
  - Test `live_orchestrator_events_are_logged_and_replay_reproduces_the_run`: a live threaded orchestrator, then a replay on a fresh runner, gives identical per-tick spikes.
- [x] `2026-12-05 10:00Z` Closed loop on a real AARNN runner (see Validation). D-003 to D-005 applied. Test `silent_layer_is_first_driven_at_full_amplitude`.
- [x] `2026-12-05 10:10Z` Circuit provenance log (owner directive, about 09:55Z): every viable, validated, functional and more optimal FPAA circuit is recorded with:
  - its FPAA reproduction bytes;
  - a PCB-ready SPICE netlist plus component and net lists;
  - the AARNN kernel portion and the evidence.

  `pika serve`'s rhythm reply gains `clocks` and `f_cab_hz` (additive). Tests: `circuit::tests` (6, including ngspice) and `improving_fpaa_circuits_are_recorded_with_netlists`. Simulate, 3 seeds × 240 s:
  - 11 records;
  - the PCB netlist is within 0.036 % of the chip model;
  - ngspice is within 0.026 % of the PCB value.
- [x] `2026-12-05 10:15Z` Milestone 3: HIL on the real Pi.Ka, through `fpaa-orchestrator hil --allow-band` over an SSH tunnel, against `pika serve` built from this branch's crate (#70 plus the rhythm clock fields).
  - 106 FPAA rhythm commands, measured within ±1.2 % of the request.
  - 4 hardware circuit records. Their PCB netlists simulate within 0.12–0.52 % of the measured frequency in ngspice.
- [x] `2026-12-05 10:55Z` Repeated on crowpi2 redeployed from main (42807f8, #70 merged).
  - 43 FPAA commands: measured −0.003 % mean, worst 0.41 % (last 20).
  - 0 frames dropped, 1 hardware record.
  - Main's service does not yet report the CAB clock, so that record says "No PCB netlist: the board did not report the CAB clock". This PR adds the fields.
- [x] `2026-12-05 10:30Z` AARNN (3 × 40, seed 2, 180 s) with the real Pi.Ka (probe arm `pika`).
  - 0 frames dropped after the queue fix, with the same step time as software.
  - The layers mostly chose software rhythms. One layer on the FPAA rhythm fell silent after the drive penalty lowered its amplitude, which led to the silent-under-drive safety rule (8789266).
- [ ] A multi-seed closed-loop study.
- [ ] A task-score (learning) objective from an embodied run.

## Validation and acceptance

All commands run in the repository root.

- `cargo test --locked --features superdense_executor,growth3d --lib -- layer_`: 31 pass, including the six new tests.
- `cargo test --locked --features fpaa-orchestrator --lib -- fpaa_link`: 3 pass (live→replay bit-exact, phase conversion, default amplitude).
- `cargo test --locked -p aarnn-fpaa-orchestrator`: 34 + 2 pass.
- `cargo clippy --locked -p aarnn-fpaa-orchestrator --all-targets -- -D warnings`: clean.
- `cargo build --release --features fpaa-orchestrator --example fpaa_orchestrator_loop`.

Closed loop setup: AARNN model, 3 hidden layers × 40 cells, 16 sensory channels with 20 Hz Bernoulli input, seed 1. Command: `target/release/examples/fpaa_orchestrator_loop --arm <arm> --model aarnn --layers 3 --seconds <s> --seed 1 --json <file>`.

**60 s runs, before D-004:**

| Arm | Mean step | Layer 0 | Layers 1–2 |
|---|---|---|---|
| off | 327 µs | 30.7 Hz rate; dominant 61.8 Hz; concentration 0.008 | silent |
| sim | 326.5 µs | FPAA rhythm 8.56 Hz at 2.03 mV/ms; dominant 8.56 Hz; concentration 0.058 | silent |
| replay of the sim log | 318 µs | identical layer statistics to the sim run | identical |
| fixed 3.5 mV/ms at 8 Hz on L1/L2 | 316 µs | — | 4.2 and 4.3 Hz; dominant 8 Hz |

**120 s runs, after D-004:**

| Arm | Mean step | Layer 0 | Layer 1 | Layer 2 |
|---|---|---|---|---|
| software | 319 µs | no drive | software rhythm; 3.5 Hz; fitness −0.117 → −0.151 | software rhythm; 1.6 Hz; fitness −0.195 → −0.231 |
| sim | 327 µs | software rhythm 16 Hz; concentration 0.075; fitness 0.010 → 0.032 | FPAA rhythm 9.41 Hz; 4.5 Hz; fitness −0.118 → −0.071 | 5.5 Hz; fitness −0.117 → −0.070 |

Fitness figures are the orchestrator's window rewards, first third → last third of the run; the drive-cost penalty makes them negative. These are single-seed figures, and the multi-seed study is pending.

## Rollout, compatibility and rollback

- The new field kinds are additive serde variants and the schema version is unchanged. Old events and snapshots still decode; old readers reject the new kinds explicitly.
- `layer_rhythms` is `#[serde(default)]`.
- Without the feature, or with `AARNN_FPAA_ORCHESTRATOR` unset or `off`, behaviour is unchanged. A build without the feature warns if the variable is set. Rollback is unsetting the variable.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| Update stall on prescaled clocks | Avoided-code sets (#70); the board marks a chip unavailable after a failed heal and the layer falls back to software. |
| Measurement noise of 0.14–0.21 % | Evolution accepts a change only beyond the tracked noise; re-measure every 10 s and resend on a > 2σ move. |
| Thrashing | Minimum dwell, hysteresis and a switch margin. |
| A drive that over-excites a layer | Health is first in the lexicographic fitness, and a Safety action clears drive on a saturated layer. |

## Surprises & Discoveries

- **CI coverage.** `runner::tests` is gated on `growth3d`; CI covers it through `--all-features`.
- **Silent deep layers.** In a small default AARNN network (3 × 40), layers 1 and 2 are silent: activity does not propagate past layer 0. A rhythmic drive supports such a grown network, but propagation is a network property worth fixing on its own.
- **Membrane units.** AARNN membranes are Izhikevich mV, not LIF units. The first amplitude scale, derived from LIF parameters (0.035/ms), could not influence them.
- **No gradient below threshold.** Every drive below a silent layer's waking threshold scores the same ("silent"), so an ES started at 0.3 × max never found the threshold.
- **Planning cost.** Planning every 10 ticks recomputes 2 s spectra about 300 times per wall second, taking a core from the runner's rayon workers.

## Decision Log

- **D-001, 2026-12-05.** FPAA output enters the network as layer-rhythm field events, not raw AER spikes.
  - The Pi.Ka has no safe real-time input path (IO5 must not be driven) and no readback except measured edges.
  - Field events keep logical time and replay determinism.
  - AER spikes from GPIO edge timestamps would need a peripheral sample envelope and a clock mapping; deferred.
- **D-002, 2026-12-05.** The schema version stays unchanged for additive field kinds. Bumping `SchemaVersion::CURRENT` would make every persisted pending field event unreadable.
- **D-003, 2026-12-05.** The default amplitude ceiling is 0.7 × threshold gap / membrane time constant.
  - LIF: from the runner's parameters.
  - Izhikevich/AARNN: 25 mV / 5 ms = 3.5 mV/ms.
  - Overridable with `AARNN_FPAA_AMPLITUDE_MAX`.
- **D-004, 2026-12-05.** A wake demand starts at full amplitude. The drive penalty then walks it down to the least drive that keeps the layer healthy, following the minimum-sufficient principle.
- **D-005, 2026-12-05.** The link plans every 50 ms of logical time; judging windows are hundreds of ms.
- **D-006, 2026-12-05.** The orchestrator gives phase relative to the applied tick. The link converts it to absolute logical-time phase, so the runner keeps no epoch state.

- **D-007, 2026-12-05 (owner directive).** A circuit is recorded when it is viable (board accepted and reported its configuration), validated (measured within the fidelity tolerance), functional (healthy window) and more optimal (reward above the best logged in its context, else the undriven baseline, by the switch margin).
  - The same configuration scoring higher only raises the bar.
  - Hardware records are always written.
  - Simulated records are written only to a named directory and are marked simulated.
  - The PCB equivalent preserves time constants, and therefore frequency, exactly. Amplitude control is a generic limiter, and the record says so.

## Outcomes & Retrospective

Status at 2026-12-05 10:00Z:

- **Working end-to-end.** The closed loop runs on a real runner, deterministically and replayably, with no step-time cost. The orchestrator selects and evolves rhythm kernels, wakes silent layers and entrains coherent ones.
- **What the FPAA adds today.** A physical, measured, drifting oscillator, not CPU savings: both rhythm kernels are computed by the runner from a frequency.
- **Blocked.** Kernel selection beyond rhythms needs the CAB routing decoded, which is the next capability unlock.
