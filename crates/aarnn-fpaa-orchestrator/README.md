# aarnn-fpaa-orchestrator

This crate decides, while AARNN networks run and grow, how to use the FPAAs
to serve them. For each layer it does four things continuously:

- assesses what the layer needs;
- selects a kernel to serve it, either on the Pi.Ka's AN231E04 chips or in
  software;
- evolves that kernel's parameters on live fitness;
- tells the Runner what to apply, as logical-time-tagged commands.

Every decision is recorded, and that log is the replay source.

It is the AARNN side of the Pi.Ka work in `crates/aarnn-an231`
(`docs/an231/README.md`) and uses the AMES measured facts
(`docs/ames/results/rhythm-2026-12-05`).

## What it can and cannot use today

| Kernel | Substrate | Status |
|---|---|---|
| `no_drive` | none | the baseline every other kernel must beat |
| `software_rhythm` | Runner | exact sine |
| `fpaa_rhythm` | AN231E04 sine oscillator, one CAB per chip | measured on crowpi2, 5 Dec 2026 (see below) |
| `synaptic_filter`, `short_term_plasticity`, `adaptive_threshold_homeostasis`, `active_dendrite`, `gap_junction_field`, `morphology_transmission`, `triplet_scaling_dale_hybrid` | AN231E04 | **unavailable** (see below) |

**`fpaa_rhythm` measurements** (crowpi2, 5 Dec 2026):
- open-loop held-out error: mean 0.33–0.38 %, worst under 1 %;
- about 70 µs per update;
- 1–100 Hz per clock band.

**Why the seven AARNN kernels are unavailable.** They have no verified
bitstream: the CAB routing banks (01/02) are not decoded, so the designs in
`fpaa/okika` cannot be built without vendor tools. They stay in software.
`fpaa-orchestrator catalogue` prints this list as JSON. The rejection
reasons also appear in every selection decision.

Rhythms cost the Runner the same CPU whichever substrate produces them. The
Runner evaluates one sine per layer per tick in both cases.

**What an FPAA rhythm adds** is a physical analogue oscillator. The network
receives the frequency that oscillator really produces: measured, drifting
with temperature, re-measured every 10 s. It never receives the requested
frequency.

**Coupling is at the frequency level.** `pika serve` does not expose
real-time edge capture, so the oscillator's phase is not tracked.
Phase-accurate coupling needs GPIO edge timestamps from the chip outputs.

**Why FPAA candidates stay in the running.** Selection keeps them on the
Pareto front through a `hardware_share` objective (AMES treats FPAAs as
first-class compute), and measured network fitness then decides. In
simulation the two substrates are indistinguishable in fitness, as expected
for frequency-level coupling.

## The loop

**1. Telemetry** (`telemetry.rs`). The input is the Runner's `ActivityFrame`s:
for each layer, its cells and spikes per tick, in logical time. From these,
over a 2 s rolling window, it computes:
- the rate;
- the dominant rhythm, from a Goertzel scan at half the window's
  resolution with parabolic refinement;
- the spectral concentration: the fraction of the activity's variance in
  that rhythm (about 1 for a pure oscillation, about 3/N for noise);
- growth;
- health: silent, healthy or saturated.

**2. Demand** (`selection.rs`). An undriven layer gets one of four demands:

| Layer state | Demand |
|---|---|
| silent | **Drive** |
| has its own coherent rhythm | **Entrain** at that rhythm |
| active but incoherent | **Organise** at the default 8 Hz |
| saturated | **Calm**: withhold drive |

Statistics are kept per context: demand kind × half-octave band × octave of
layer size.

**3. Selection** (`selection.rs`) runs in stages:

1. Hard constraints:
   - the kernel is available;
   - its worst measured error is within tolerance (2 %);
   - the demanded band is within the FPAA's reach (2–100 Hz);
   - the board is ready and does not need a heal;
   - a free oscillator exists on a chip that is not backing off. There is
     one rhythm per chip, because a measurement reads the chip's output.
2. A Pareto front over:
   - benefit: the optimistic posterior of fitness;
   - fidelity;
   - economy (latency);
   - hardware share.

   These are never collapsed into one score.
3. Thompson sampling on the Gaussian posterior of each kernel's fitness in
   this context. An untried kernel gets a neutral prior (the context's
   mean). A grown layer borrows from its nearest size with doubled
   uncertainty.
4. Hysteresis: a challenger must beat the incumbent's sample by 0.02.

Selection is reconsidered every 6 evaluation windows.

**4. Evolution** (`evolution.rs`) runs a (1+1)-ES per assignment:
- **Parameters:** `log2_ratio` (target = demand band × 2^ratio) and
  `amplitude`. `phase_rad` is kept for multi-layer phase objectives and is
  not evolved.
- **Step size:** adapted by the 1/5th success rule.
- **Judging:** each mutant gets a settle period (300 ms) and a 2 s window.
- **Acceptance:** a mutant replaces its parent only if:
  - its health is no worse; **and**
  - its fitness beats the parent's mean by more than one noise standard
    deviation of the difference.
- **Noise estimate:** a rejected mutant sends the layer back to its parent,
  which is then re-evaluated; those re-evaluations supply the noise
  estimate.
- **Elite archive:** an archive per context and kernel seeds new and grown
  layers.
- **Lineage log:** every judgement is recorded.

**Fitness** is compared lexicographically:
1. Health.
2. Primary fitness:
   - the task-score slope, when the Runner reports a task signal;
   - otherwise, the spectral concentration at the driven frequency (at the
     dominant rhythm for `no_drive`), minus 0.1 × relative amplitude
     (drive economy).
3. Cost.

**5. Safety.**
- A layer that saturates under drive has its amplitude halved at once.
- A failed FPAA write or measurement backs that chip off exponentially, and
  the layer moves to the software rhythm with the same parameters.
- If the board stops being usable, every hardware rhythm moves to software.
- A layer that stops reporting is retired with a clear command.

## Commands for the Runner

```text
SetLayerRhythm { layer, amplitude, freq_hz, phase_rad, source, effective_tick, staleness_ticks }
ClearLayerRhythm { layer, effective_tick }
```

**When to apply a command.** At the first tick boundary at or after
`effective_tick`, and log the tick actually used.

**What to compute.** From then on, add the following to the layer's drive,
where `t_eff_ms` is the logical time of the tick the command was applied
at:

```text
amplitude * sin(2*pi*freq_hz*(t_ms - t_eff_ms)/1000 + phase_rad)
```

**Superseding.** Each command fully specifies the layer's rhythm, so a newer
command for a layer replaces an older one.

**Hardware source fields.** For `source = fpaa`:
- `freq_hz` is the measured frequency;
- `requested_hz` and `uncertainty_hz` (one standard deviation) are
  recorded alongside it;
- `staleness_ticks` is the age of the measurement at `effective_tick`.

**Logical time** (spec INV-002 / INV-015):
- `effective_tick` is always at least the decision tick plus
  `latency_margin_ticks` (5).
- Nothing is timed by packet or wall-clock arrival.

**Replay.**
- The orchestrator's decisions are a pure function of the frames and the
  seed. The integration test checks this through the decision-log digest.
- Hardware measurements enter only through the recorded commands, so a
  replay uses the log, not the board.

## Running it beside a network

`OrchestratorHandle::spawn(cfg, board, runtime)` starts the worker thread.
The board is used only on that thread.

- **`handle.offer(frame)`** never blocks: a full queue drops the frame and
  counts it.
- **`handle.drain_commands()`** returns ready commands, ordered by effective
  tick.
- **Planning** happens at every plan boundary the frames cross, so a backlog
  does not change the decisions.
- **If the worker panics:**
  - the caller is unaffected;
  - every layer the worker was driving gets a clear command;
  - `stats().last_error` says why.

## Circuit provenance log

The orchestrator writes a record whenever a circuit configured on the FPAA meets all four conditions:

- **Viable:** the board accepted the update and reported its configuration.
- **Validated:** the output was measured on the chip within `fidelity_tolerance_pct` of the request.
- **Functional:** the layer it drives was healthy over the judged window.
- **More optimal:** its reward beats the best already logged for its context (demand kind, rhythm band and layer size) by `switch_margin`. If nothing has been logged in that context yet, it must beat the undriven baseline instead.

A record is made for an accepted mutant or a re-validated parent. The same configuration scoring higher later only raises the bar; it does not make a new record.

Each record (`circuit::CircuitRecord`, as JSON) contains:

| Section | Contents |
|---|---|
| `fpaa` | How to rebuild it on the FPAA: chip, CAB, the primary design's fingerprint, the eight capacitor codes, the clock codes, f_CAB, and the exact blocks to write (bank, byte, data, and what each byte means). |
| `behaviour` | Requested, model-predicted and measured frequency, with uncertainty and tolerance. |
| `aarnn` | The kernel portion it implements:<br>• the layer, the demand (wake drive, entrainment pacemaker or organising rhythm) and its context;<br>• the runner interface (`LayerRhythm` field kinds, applied as `amplitude * sin(2 pi f t + phase) * dt` in the input phase);<br>• amplitude, phase and frequency ratio. |
| `evidence` | The judged fitness, reward, previous best, baseline and margin, and whether it was an accepted mutant or a validated parent. |
| `spice` | A continuous-time netlist for a dedicated PCB (below), with a component list and net/connection list. |
| `spice_check` | The netlist simulated (ngspice when installed): simulated frequency and error against the hardware measurement. |

**The PCB equivalent.**

- A switched capacitor C clocked at f_CAB acts as `R = 1/(f_CAB*C)`.
- Built as a two-integrator loop plus an inverter (one quad op-amp), each integrator keeps the chip's time constant `(C0+C1)/(f_CAB*C3)` and `(C4+C5)/(f_CAB*C6)`. It therefore runs at the chip's frequency.
- Resistors (E96) and C0G capacitors (E12) are chosen together so the frequency-setting product is matched. Across 11 simulated records the PCB value is within 0.04 % of the chip model, and ngspice agrees with it within 0.03 %.
- **What the PCB does not reproduce.** On the chip, amplitude comes from codes 2 (damping) and 7 (regeneration) through the switched-capacitor op-amp. The PCB uses a start-up regeneration resistor and a 1N4148 limiter (about 0.7 V) instead, so its frequency and quadrature match the chip but its amplitude and distortion do not.

**Where the records go.**

- Hardware runs always write them: `hil --circuit-dir`, or `AARNN_FPAA_CIRCUIT_DIR`, else `~/.local/state/aarnn/fpaa-circuits`.
- Simulated runs write them only when a directory is given, and mark them `fpaa_simulated`.
- Each record is written as `<id>.json` plus `<id>.cir`, and appended to `index.jsonl`.
- `--spice`/`AARNN_FPAA_SPICE` picks the simulator; `off` skips the check.

## CLI

```sh
fpaa-orchestrator catalogue
fpaa-orchestrator simulate --layers 4 --seconds 240 --seed 1 [--no-evolve] [--decisions log.jsonl] [--json]
fpaa-orchestrator hil --addr 127.0.0.1:7979 --layers 4 --seconds 60 [--allow-band]
```

**`simulate`** runs the loop on a synthetic network with a simulated board.
The network's layers are noise-driven damped oscillators, in four types:
resonant, diffuse, quiet and growing. The board reproduces the measured
calibration error, measurement noise, drift and occasional rejected
updates.

**`hil`** runs in real time against `pika serve` and sends only these
requests:
- `status`;
- `band`, only with `--allow-band` (it sets the CAB clock through the
  service's own `set_band`);
- `rhythm`;
- `measure`.

It never programs the board, never heals it, never writes routing banks and
never pokes bank 00 directly.

It refuses to start in two cases:
- the board is not ready;
- the service has no `rhythm` operation. Services that predate aarnn_rust
  PR #70 lack it. A malformed request is used as the probe, so nothing
  changes on the board.

## Results (simulated, 5 Dec 2026)

**Setup:**
- 4 layers, 240 s, eight seeds;
- each run compared against a control that selects kernels but never
  evolves their parameters.

**Measure:** mean primary fitness of the evaluation windows in the last third
of the run.

**Result:**

| | Value |
|---|---|
| Evolution vs control | +0.110 (sd 0.068) |
| Seeds better with evolution | 8 of 8 |
| Mutant acceptance | about 9 % |
| Evaluation windows on the FPAA rhythm | 12–71 % of windows, varying by seed |

Reproduce with:

```sh
for s in 1 2 3 4 5 6 7 8; do
  fpaa-orchestrator simulate --seconds 240 --seed $s --json > evo-$s.json
  fpaa-orchestrator simulate --seconds 240 --seed $s --no-evolve --json > ctl-$s.json
done
```

Compare `late_mean_primary` between the two files for each seed.

## Next steps

- **Runner seam:** apply the commands as per-layer rhythm field events.
- **Phase-accurate coupling:** edge capture in `pika serve`.
- **Multi-layer phase objectives:** the resonance hypothesis.
- **The seven kernels:** decode the CAB routing banks so they can run on the
  chips.
