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

## Distributed FPAA access

AARNN is distributed: any node, on any host, can use FPAAs wherever they
are on the network, and each FPAA is used to its full capacity before
another is added. The ExecPlan is `docs/execplans/fpaa-distributed.md`.

```text
AARNN node (any host)                       FPAA host (Raspberry Pi, stack of Pi.Ka HATs)
  Runner <-> OrchestratorFieldSource          fpaa-gateway (LAN, authenticated)
  Orchestrator thread                           leases over CABs: packing, sharing
    FpaaPool --- HTTP (fpaa:use) ------------>   board 0 worker -> pika serve 127.0.0.1:7979
      RemoteFpaaBoard per gateway                board 1 worker -> pika serve 127.0.0.1:7980 ...
      PikaServeBoard (local, no gateway)            status | band | rhythm | measure only
  demand reporter --POST--> AMES hub <--heartbeat per board-- gateway
                            (registry, packing, capacity, recommendations -> estate)
```

**Boards.** A host may carry a stack of Pi.Ka HATs (default maximum 8,
`FPAA_GATEWAY_STACK_MAX`). Each board has its own `pika serve` and its own
worker and health in the gateway; board ids are `host:index`. The gateway
numbers chips across its stack (board `b` chip `c` is gateway chip
`b * chips_per_board + c`) and every slot it reports names its `board_id`
and `local_chip`. One `pika serve` addressing several boards is
configurable (`ADDR#board=K`) but refused unless
`FPAA_GATEWAY_PIKA_MULTIBOARD=1` says the service takes a `board` field;
the per-board addressing (chip-select lines, jumpers, reset) is being
researched and `crates/aarnn-an231` is unchanged.

**Resources, not chips.** Capacity is counted in CABs (four per chip;
op-amps, capacitor banks, comparators and IO cells as the routing decode
exposes them). `FPAA_GATEWAY_CABS` lists, per board, which CABs hold which
circuit and which drive a measured output. A chip has one measured output
per IO5 pin its primary routes a comparator to, so at most one measured CAB
per (chip, pin): Okika `4osc` (the production primary today) puts a measured
`sine_oscillator` in CAB 1 of each chip on IO5P; the two-slot primary
(`aarnn_an231::routing::two_slot_primary`, `FPAA_GATEWAY_CABS=two-slot`)
puts one in CAB 2 on IO5P and one in CAB 3 on IO5N, so a Pi.Ka offers eight
measured rhythms. `pika serve` measures each CAB on the pin its record
routes it to and names that pin in its reply; the gateway refuses a reply
that does not confirm a configured pin (a service older than pins reads
IO5P whatever is asked). Each
kernel declares what an instance consumes (`catalogue::ResourceDemand`):
`fpaa_rhythm` needs one `sine_oscillator` CAB with a measured output and is
shareable; the seven analogue kernels are whole-chip primaries no gateway
can serve until a primary composes them (refused `no_circuit`; remote
programming is never offered). The lease rules (`src/lease.rs`):

- **Packing.** A lease may name CABs, or ask for a `count`: the gateway
  joins compatible shared circuits first, then takes free matching CABs
  best-fit (on the chips already most used), so whole chips stay free for
  circuits that need them. Different circuits for different nodes share a
  chip by CAB.
- **Sharing (multiplexing).** A `shared` lease names the value it wants
  (`target_hz`) and its `tolerance_pct`. It joins a running circuit whose
  value is within that tolerance, whichever node or network holds it. A
  change applies only if it is inside every holder's tolerance band; if
  not, a holder still within tolerance of the running value keeps it
  (`kept_shared_setpoint`), otherwise the change is refused
  (`share_conflict`) with a free CAB to split onto. Each consumer receives
  the measured value; within `FPAA_GATEWAY_SHARE_REUSE_MS` (1000) a second
  consumer gets the same measurement with its age (`cached_age_ms`), added
  to its staleness. Consumers per circuit are counted.
- **Time division** (`time_shared`) is explicit and off by default
  (`FPAA_GATEWAY_TDM`). When on, it is still refused unless the kernel
  declares a switch profile whose overhead is under
  `FPAA_GATEWAY_TDM_MAX_OVERHEAD` (0.25); AMES measured 84-97 % for neuron
  emulation, and no kernel declares one today (a continuous oscillator
  cannot be time-shared without breaking every consumer's rhythm).
- **Lifetime and fairness.** TTL 30 s, renewed every 10 s, released
  explicitly or on expiry; a node refused a busy CAB is queued and a freed
  CAB is reserved for the first in its queue for 20 s; a per-node maximum,
  and no more than a fair share while others wait. The CAB clock is
  chip-wide, so a `band` change needs the requester to be the chip's only
  holder.

**Safety.** Every `pika serve` stays loopback-only and keeps its board,
its safety rules and its local auto-heal; the gateway refuses a
non-loopback address. Only `status`, `band` (with
`FPAA_GATEWAY_ALLOW_BAND=1`), `rhythm` and `measure` are forwarded; there
is no route or internal operation for programming, healing, sweeping or
raw updates. A request that cannot start within its board queue deadline
is refused and never sent late; a write whose lease ended while it queued
is dropped. Leases are visible in `GET /fpaa/v1/status` and the
heartbeats; `fpaa:control` revokes any lease or stops all leasing
(spec INV-017).

| Method and path | Access | Body / reply |
|---|---|---|
| `POST /fpaa/v1/leases` | `fpaa:use` | `{node_id, host, slots: [{chip, cab}] or count, board?, band_hz: [lo, hi], kernel, mode?: exclusive\|shared\|time_shared, target_hz?, tolerance_pct?}` → 201 `{lease_id, slots, placement: [{chip, cab, board_id, local_chip}], mode, accept_hz, ttl_s, renew_every_s, expires_in_s, gateway_id, hardware}`; 409 `slot_busy` (`queue_position`, `retry_after_s`), `no_circuit`, `node_limit`, `fair_share`, `tdm_refused`; 503 `board_unusable`, `stopped` |
| `POST /fpaa/v1/leases/{id}/renew` | owner | → `{expires_in_s, ttl_s, renew_every_s}`; 404 unknown, 410 expired or revoked |
| `DELETE /fpaa/v1/leases/{id}` | owner, or `fpaa:control` (revoke) | → `{released, revoked}` |
| `POST /fpaa/v1/leases/{id}/band` | owner, leased CAB | `{chip, cab, lo_hz, hi_hz}` → `{applied, ...}`; 409 `band_conflict` |
| `POST /fpaa/v1/leases/{id}/rhythm` | owner, leased CAB, Hz within the lease's band | `{chip, cab, hz, tolerance_pct?}` → `pika serve`'s rhythm report + `gateway_ms`, `board_id`, or `{kept_shared_setpoint, expected_hz}`; 409 `share_conflict` (`alternative`) |
| `POST /fpaa/v1/leases/{id}/measure` | owner, leased measured CAB | `{chip, cab?, expected_hz}` (`cab` required when the lease holds both measured CABs of the chip; send it only to a gateway whose status lists `pin`) → `{chip, cab, pin, hz, uncertainty_hz, gateway_ms, board_id, cached_age_ms?}` |
| `GET /fpaa/v1/status` | `fpaa:observe` | `boards` (usability, packing), `slots` (board, local chip, circuit, measurable, `pin` of a measured CAB, state, consumers, setpoint), leases, queue, `resources_total`/`resources_in_use`, `packing_efficiency`, `consumers`, `shared_leases`, `stack_positions_used`/`max`, policy, counters |
| `POST /fpaa/v1/admin/stop`, `/resume` | `fpaa:control` | emergency stop: revoke all, refuse new leases |
| `GET /healthz`, `GET /metrics` | none | `{"ok":true}`; Prometheus text (`fpaa_gateway_*{host,board}`, including `fpaa_gateway_packing_efficiency`, `fpaa_gateway_circuit_consumers`, `fpaa_gateway_stack_positions`) |

Errors are JSON `{"error": code, "detail": ...}`. Bodies are capped
(16 KiB), unknown fields are refused, every id and number is validated,
and requests are rate-limited per address and per principal (429).

**Heartbeat** (one per board, `POST /api/ames/v1/fpaa/boards/heartbeat`):
the contract's v1.1 fields (`board_id`, `host`, `endpoint`, `chips`,
`slots_total`, `slots_in_use`, `leases` with local chips, `kernels_available`,
`healthy`, `needs_heal`, `interval_s`, `version`), the v1.2 packing fields
(`resources_total` and `resources_in_use` as `{cabs, opamps, cap_banks,
comparators, io}`, `circuits: [{chip, cab, kernel, consumers, shared}]`,
`packing_efficiency`, `shared_leases`, plus `consumers`), the stacking
fields (`stack_index`, `stack_positions_used`, `stack_positions_max`,
`gateway_id`) and additive ones (`cabs_physical`, `physical_utilisation`,
`waiting_nodes`, `gateway_refused_capacity_total`, `hardware`, `reach_hz`,
`auth_mode`, `stopped`, `tdm_enabled`).

**Authentication** (`src/access.rs`) is the shared `service_access`
contract, by Gail's mechanism: the bearer token goes to Customers'
`/api/session`, and only an explicit `fpaa` entry grants anything
(`observe`, `use`, `control`; no human fallback; service accounts need
their own entry). Results are cached for 30 s (denials 5 s). A static
token file (`dev_token`) is for development only, and `off` is accepted
only on a loopback listener.

Gateway environment:

| Variable | Default | Meaning |
|---|---|---|
| `FPAA_GATEWAY_LISTEN` | `0.0.0.0:7980` | LAN address |
| `FPAA_GATEWAY_PIKA_ADDRS` | `127.0.0.1:7979` | one `pika serve` per board, comma-separated, in stack order (`ADDR#board=K` for a multi-board service); `FPAA_GATEWAY_PIKA_ADDR` is the single-board form; all must be loopback |
| `FPAA_GATEWAY_PIKA_MULTIBOARD` | off | the service takes a `board` field |
| `FPAA_GATEWAY_STACK_MAX` | 8 | boards one host can stack |
| `FPAA_GATEWAY_BACKEND` | `pika` | `sim[:SEED]`: built-in simulated boards (`FPAA_GATEWAY_SIM_BOARDS`, default 1); the gateway then reports `hardware: false` |
| `FPAA_GATEWAY_HOST` | this host's short name | board ids are `host:index` |
| `FPAA_GATEWAY_ADVERTISE_URL` | `http://<host>:<port>` | the URL nodes use |
| `FPAA_GATEWAY_CABS` | `0:1,1:1,2:1,3:1` | per board: `chip:cab[=circuit[:measured\|:io5p\|:io5n]]` (bare = measured `sine_oscillator` on IO5P; `io5n` for a chip's second measured CAB), or `two-slot` (CAB 2 on IO5P and CAB 3 on IO5N of four chips; needs a `pika serve` with pins and the two-slot primary); `FPAA_GATEWAY_SLOTS` is the older name |
| `FPAA_GATEWAY_REACH_HZ` | `0.5,120` | bands and rhythms are limited to this |
| `FPAA_GATEWAY_ALLOW_BAND` | off | forward `band` (sets the chip's CAB clock through `pika serve`) |
| `FPAA_GATEWAY_LEASE_TTL_S`, `FPAA_GATEWAY_RENEW_S`, `FPAA_GATEWAY_RESERVE_S` | 30, 10, 20 | lease timing |
| `FPAA_GATEWAY_MAX_SLOTS_PER_NODE` | all CABs | |
| `FPAA_GATEWAY_SHARE_REUSE_MS` | 1000 | a shared circuit's measurement is reused within this age |
| `FPAA_GATEWAY_TDM`, `FPAA_GATEWAY_TDM_MAX_OVERHEAD` | off, 0.25 | explicit time division |
| `FPAA_GATEWAY_AUTH_MODE` | `service_access` | or `dev_token`, or `off` (loopback only) |
| `FPAA_GATEWAY_CUSTOMERS_API_BASE` | — | required for `service_access` |
| `FPAA_GATEWAY_CUSTOMERS_TIMEOUT_MS` | 3000 | |
| `FPAA_GATEWAY_DEV_TOKEN_FILE` | — | `<token> [observe\|use\|control] [subject]` per line |
| `FPAA_GATEWAY_RATE_PER_S`, `FPAA_GATEWAY_RATE_BURST` | 20, 60 | per principal (4× per address) |
| `FPAA_GATEWAY_BODY_LIMIT_BYTES` | 16384 | |
| `FPAA_GATEWAY_PIKA_TIMEOUT_S`, `FPAA_GATEWAY_QUEUE_WAIT_S`, `FPAA_GATEWAY_QUEUE_DEPTH` | 15, 3, 16 | per-board worker |
| `FPAA_GATEWAY_STATUS_S` | 2 | board status poll and lease expiry |
| `AMES_HUB_URL`, `AMES_HUB_TOKEN_FILE`, `FPAA_GATEWAY_HEARTBEAT_S` | —, —, 10 | heartbeats; a missing hub never blocks the gateway |

`fpaa-gateway --check` validates the environment and prints the
configuration without secrets.

**The node side.** `RemoteFpaaBoard` (`src/remote.rs`) is a gateway as an
`FpaaBoard`. In exclusive mode it leases a CAB on first use; in shared mode
at the first write, when the value wanted is known. It renews on a
background thread; a lease the gateway no longer knows fails the next
write, so the orchestrator backs the chip off and moves the layer to
software. Writes are never re-sent after a timeout; reads are re-sent
once after a connection failure only. A measurement's age is the network
transport time (round trip minus `gateway_ms`) plus any reuse age, rounded
up to `staleness_quantum_ms` (5 ms), and it is added to the command's
`staleness_ticks` (logical time; the conversion assumes the Runner runs in
real time, the only regime in which a physical oscillator's frequency
means anything to it).

`FpaaPool` (`src/pool.rs`) is every board the node can reach, as one
`FpaaBoard`:

- members: a `pika serve` on this host that no gateway fronts (`local=`),
  gateways listed explicitly (`URL#CHIPS` pins gateway chips), and the
  gateways in the AMES hub's registry (`GET /api/ames/v1/fpaa/boards`,
  re-read every 30 s in the background; boards of one stack share an
  endpoint and are one member);
- only CABs holding the kernel's circuit (with a measured output when it
  needs one) are offered, each with the pin it is measured on; the slot
  table gives one rhythm per measured output (two per chip on a two-slot
  board, one otherwise);
- each member's chips get global ids once (best first), so the
  orchestrator core is unchanged; `locate` maps an id back to the physical
  board (`host:index`) and its own chip, and circuit records carry
  `fpaa.board_id` and `fpaa.host`;
- ranks: this host first (0), then remote boards by measured round trip
  (1000 + ms); a CAB other nodes hold +500 (+100 for a shared circuit in
  shared mode); unusable members +100000;
- a member, or one board of a stack, that is unreachable, needs a heal or
  lost a lease fails its slots at once until a probe finds it usable, so
  layers fall back to software on the existing path;
- the first discovery and probes run on the orchestrator thread, so runs
  against healthy boards make the same decisions every time.

Node environment (`src/fpaa_link.rs`): `AARNN_FPAA_ORCHESTRATOR=pool[:ARGS]`
(ARGS: a hub URL, or `;`-separated `hub=URL`, `gateways=URL[#CHIPS],...`,
`local=ADDR`), `AARNN_FPAA_GATEWAYS`, `AARNN_FPAA_TOKEN_FILE`,
`AMES_HUB_URL`, `AMES_HUB_TOKEN_FILE`, `AARNN_FPAA_STALENESS_QUANTUM_MS`,
`AARNN_FPAA_SHARE=1`, `AARNN_FPAA_SHARE_TOLERANCE_PCT` (2),
`AARNN_FPAA_NODE_ID` (else `NM_NODE_ID`, `AARNN_NODE_ID`),
`AARNN_FPAA_HOST`, `AARNN_FPAA_BRAIN_ID` (else `NM_BRAIN_ID`),
`AARNN_FPAA_DEMAND=off`, `AARNN_FPAA_DEMAND_INTERVAL_S` (30),
`AARNN_FPAA_WANT` (`all`, `none` or a list of analogue kernels).

**Demand reports** (`src/demand.rs`): every 30 s a node POSTs
`/api/ames/v1/fpaa/demand` to the hub with the contract's fields
(`node_id`, `host`, `brain_id`/`network_id`, `layers_total`,
`layers_fpaa_served`, `layers_wanting_fpaa_unserved`, `kernels_wanted`,
`rtt_ms_to_boards` per physical board, `interval_s`) and additive ones
(`hardware_share`, `migration`, `boards`, `tick`, `unix_s`, `version`).
`kernels_wanted` includes the unavailable analogue kernels the node runs
in software, one instance per hidden layer: that is what tells the estate
which kernel to decode or build next. A layer counts as wanting the FPAA
unserved only when no oscillator could serve it after the gateway packed
and shared (none free or shareable, board unusable, lease refused,
hardware failure), never when selection preferred software. Failures are
counted in the runtime stats and never stop anything.

**When to add a board.** The hub recommends another FPAA unit at a host
only when the boards that host's nodes can reach are packed (packing
efficiency at or above the threshold, 0.85 by default) **and** demand is
still unmet over the assessment window. Otherwise it recommends packing or
sharing (`pack_or_share`), naming the free CABs or the compatible demands.

## The software-to-hardware route

Every kernel function has a place on a ladder
(`catalogue::MigrationRoute`):

```text
Software -> FpaaVerified -> DedicatedPcb -> Asic
```

A stage advances only when the next rung has a passing AMES functional
verdict measured on that substrate **and** a passing fidelity gate (a
separate biological-fidelity verdict against the biological reference),
and nothing blocks it. It never advances on function alone. A function may
be served from the next rung as a measured, logged, replayable trial before
it qualifies; that gathers the gates' evidence and does not advance it.

| Function | Stage | Functional (next rung) | Fidelity gate | Blockers |
|---|---|---|---|---|
| `layer_rhythm` (`software_rhythm`, `fpaa_rhythm`) | Software (FPAA serves it as a trial) | pass (crowpi2, 0.38 % mean, 0.99 % worst) | not established: frequency only | phase-accurate coupling needs edge capture |
| the seven analogue kernels | Software | not tested | not tested | CAB routing (banks 01/02) not decoded |

Each node reports each kernel's hardware share (instances served by
hardware ÷ all instances of its function) in its demand reports, and the
hub turns demand, packing, RTTs and registry state into recommendations:
pack or share, add a board at a host, build a dedicated PCB, decode or
build a kernel, or use an alternative circuit.

## Next steps

- **Runner seam:** apply the commands as per-layer rhythm field events.
- **Phase-accurate coupling:** edge capture in `pika serve`.
- **Multi-layer phase objectives:** the resonance hypothesis.
- **The seven kernels:** decode the CAB routing banks so they can run on the
  chips.
- **Distributed:** the real-hardware smoke test of `fpaa-gateway` on
  crowpi2; per-board addressing for a stack of Pi.Ka HATs (research in
  progress); layers of one node sharing a circuit inside the orchestrator
  (sharing is across nodes today, at the gateway); and mTLS between nodes
  and gateways (bearer tokens over plain HTTP on the LAN today).
