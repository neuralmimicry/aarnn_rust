# AMES autonomous circuit discovery

AMES decides which FPAA circuits to search for next and runs the searches. It ranks the results, keeps the best-known design for each kernel and context, and asks a person to approve each hardware window. It also learns the device model's error from hardware measurements. It does this with intelligence that already exists in the NeuralMimicry estate:

- live pool demand and capacity from the AMES hub;
- spare cluster time from Slurm;
- memory alerts from Prometheus;
- Gail as a design adviser;
- Conductor for decisions only a person may take.

Two goals stand above everything else:

- the biomimicry of real neurons, never a simplification passed off as one;
- FPAAs as first-class compute, packed before more hardware is bought.

The loop runs in `aarnn-ames-web` (the hub) as one background task. It is off by default.

## What runs on its own, and what waits for someone

| Part | v1 state |
|---|---|
| Node records reach the hub (push queue, global ids, backfill) | Runs on every pool or Pi.Ka node with `AARNN_FPAA_HUB_URL` set |
| Prioritise from demand, packing, verdict gaps and borderline seeds | Runs (`plan` or `run`) |
| Submit harness runs (local or Slurm), poll, ingest, retry, yield | Runs in `run` mode once the owner enables a provider |
| Rank: functional-first Pareto fronts, two verdicts kept apart | Runs |
| Promote a new best-known design and publish `/discovery/best` | Runs |
| Hardware-in-the-loop (HIL) windows | **Asks only.** AMES files a request that waits for a person; it never touches a board |
| Recalibrate the device model from hardware records, track drift | Runs. It reports measured/predicted per board, chip and clock, and drift per day; folding these into the harness device model is an open item |
| Gail adviser | **Off until the owner provisions a token** |
| Conductor work items | **Off until the owner provisions a token** and adds the human-only tag to policy |
| NMC and Tracey signals | Interface specified below, not implemented |
| Interwoven merging: compatible circuits on one board, selected by stimulus physics | Runs (`plan` proposes, `run` verifies in ngspice and stores); see section 6a |

## 1. Records reach the hub

Before this change, nodes wrote provenance records only to their local circuit directory. Ids were unique only on one node: the same id appeared on different nodes, and repeats got `-2` suffixes.

Now:

- **Global ids.** When the orchestrator runtime writes a record, it assigns the id `<node>-<local id>-<12 hex of the body hash>`. `<node>` is the node id (falling back to the host name) cut to 32 characters, and the whole id is at most 128 characters, which passes the hub's id rule. `origin {node_id, host, local_id}` keeps the local id. The decision log still uses the local id, so runs stay deterministic. The body hash leaves out `id` and `origin`, so the same logged event always has the same hash.
- **Push queue.** `aarnn-fpaa-orchestrator::hub_sync::CircuitPusher` is one background thread per runtime. It uses a bounded channel (256) and `try_send`, so the simulation never waits. It POSTs each record to `POST /api/ames/v1/circuits`, and the ledger `<circuit dir>/.hub-sync.jsonl` remembers what was sent. The queue is the circuit directory itself, so an overflow or a restart loses nothing: a rescan every 300 s picks up anything not in the ledger.
  - 201 means stored; any other 2xx means the hub already had it.
  - 400, 413, 415 and 422 mean refused. The refusal is written to the ledger and never retried.
  - 401 and 403 back off for 10 minutes.
  - Anything else backs off exponentially, up to 10 minutes.
- **Backfill.** At start-up the pusher offers every record already in the directory. A legacy record is given a global id at send time; files on disk are never changed.
- **Idempotent hub.** The hub's ingest dedupes by body hash. A record that was copied by hand and then pushed again under its global id is reported as a duplicate, not stored twice.
- **Switches.** `AARNN_FPAA_CIRCUIT_PUSH=off` and `AARNN_FPAA_CIRCUIT_BACKFILL=off` turn these off. The token comes from `AARNN_FPAA_HUB_TOKEN_FILE` (the same one the demand reports use). The `fpaa-orchestrator hil` binary reads `AMES_HUB_URL` and `AMES_HUB_TOKEN_FILE`.
- **Counters.** The runtime's `RuntimeStats` gains `circuits_pushed`, `circuits_push_duplicates`, `circuits_push_rejected`, `circuits_push_errors`, `circuits_push_pending`, `circuits_push_dropped` and `circuits_push_last_error`.

## 2. The loop

`AMES_DISCOVERY` is `off` (the default), `plan` or `run`. Each tick (30 s by default) does these steps in order:

1. **Demand.** It reads the hub's capacity view: instances of each catalogue kernel wanted by live nodes, and `decode_or_build_kernel` recommendations.
2. **Take in.** It polls running jobs, reads `<work dir>/<task>/out/digest.json`, and checks that the kernel, device, seed and context match the task. It also imports digests found in `AMES_DISCOVERY_IMPORT_DIRS`, from runs made by hand.
3. **Prioritise.** Tiers are lexicographic, with no weighted score:
   - 0: wanted, and no functional design yet;
   - 1: wanted, and no biological design yet;
   - 2: wanted, with contexts still untested;
   - 3: not wanted now, with contexts still untested;
   - 4: nothing left to run (new hypotheses are needed).

   Within a tier, the order is: decode-or-build first, then the most instances wanted, then the most work left. A kernel's work is each registered context (plus accepted adviser proposals) on each device model, with the measured Pi.Ka model first. A context and device get another seed only while the best candidate's verdict is borderline, up to `max_seeds` (3); this is the value-of-information rule. Every priority carries its reasons: demand, best so far, packing ("fits N per chip, so the demand needs M chips") and work left.
4. **Queue.** It queues one task per kernel per pass, round robin, up to 12 open tasks. A task that has failed `max_attempts` times is not queued again.
5. **Submit** (only in `run` mode). It submits at most one task per tick, and only when every gate passes:
   - a provider and a work directory are configured;
   - fewer than `max_concurrent` (1) jobs are running;
   - fewer than `max_jobs_per_day` (24) have been submitted today;
   - a capacity signal is working (Prometheus), unless `AMES_DISCOVERY_REQUIRE_SIGNALS=off`;
   - the provider reports room.

   When the gate is closed, the reason is logged once, as a decision.
6. **Yield.** If another user's Slurm job has been pending for `AMES_DISCOVERY_SLURM_YIELD_S` (60 s), it cancels its own jobs and queues them again, without counting an attempt.
7. **Promote.** A result that changes the best candidate for its (kernel, context, device) becomes a promotion, provided the candidate is working: the functional verdict on every held-out instance and no design-rule violation (`working::design_working`, see [hub-retention-and-ranking.md](hub-retention-and-ranking.md)). The promotion records the uses it is working for.
8. **Adviser and Conductor.** These start in the background when they are due, and the tick never waits for them.
9. **Persist.** It writes `<state dir>/discovery.json` atomically when anything changed. Tasks, results, decisions (the last 1000), promotions, approvals, proposals and adviser notes are each capped. Results beyond `AMES_DISCOVERY_MAX_RESULTS` (2000) leave the state least useful first; working and promoted results always stay, and run files are only ever deleted by storage pruning ([hub-retention-and-ranking.md](hub-retention-and-ranking.md)).

The searches are the existing AMES kernel harnesses (`ames --device <model> kernel <harness> --out D --seed S --threads N --device-seeds K <params>`). Each run now also writes `digest.json` (`ames.kernel-digest/1`): every candidate's two verdict counts over the held-out device instances, the worst metric-to-threshold ratio, instances per chip, host I/O per step and notes. The digest is always marked `SIMULATED`.

### Kernel registry

`crates/aarnn-ames-web/assets/kernel-registry.json` lists for each kernel:

- the harness;
- the catalogue kernel names the pool asks for;
- the bounded parameters (flag, labels, default, min, max), taken from the engine defaults and the GA's ranges;
- the seed contexts;
- the hardware path (`hil.possible`, `path`, `requires`, or a `blocker`).

It also lists the catalogue kernels that have no harness yet (morphology transmission).

A new kernel or device plugs in through one registry entry. The harness must then write a digest. `AMES_DISCOVERY_REGISTRY` points the hub at a different registry file. A test in `aarnn-ames` (`kernel_registry::tests`) fails if the registry and the harnesses that write digests drift apart. The soma harness and the subthreshold floating-gate device being built on other branches plug in the same way.

## 3. Ranking

These rules come from `discovery/registry.rs`:

- **Verdicts.** `biological` means every held-out instance passed both verdicts. `functional_only` means every instance passed the functional verdict but not the biological one; it is labelled "functionally equivalent only: not biological mimicry" everywhere it appears. `fails` means some instance failed the functional verdict. `invalid` means the design broke a device constraint. A functional-only design is never presented as biological mimicry.
- **Functional-first.** Every candidate that passes the functional verdict ranks before every candidate that fails it. Within the passing candidates, biological ranks before functional-only.
- **Pareto, not a weighted score.** Within a verdict class, the objectives are:
  - the worst ratio (lower is better);
  - instances per chip (higher is better; this is the pack-first rule);
  - host reads and writes per step (lower is better);
  - instances in real time on the board's measured host path (higher is better; `host_budget` below).

  `rank` is the front number. `functional_front` and `biological_front` mark the non-dominated sets, which are computed separately.
- **Host budget (PROPOSED).** AMES is meant to accelerate AARNN, and a design the host cannot feed accelerates nothing. `host_budget` (on every ranked candidate and in `/discovery/best`) counts one update frame per per-step host write, at the harnesses' 1 ms step:
  - `frames_per_bio_s`: frames one instance needs per biological second;
  - `instances_real_time`: instances one Pi.Ka runs in real time on its measured bus (885 frames/s for the whole board, crowpi2, 5 Dec 2026), at most `per_chip` on each of its 4 chips;
  - `speed_max`: biological seconds per wall second one instance can reach on that bus (`null` when the host path does not limit it);
  - `instances_real_time_sequencer` and `speed_max_sequencer`: the same with the ASSUMED timed sequencer (1e5 frames/s per chip). This is for the hardware comparison only, and ranks nothing.

  Comparator reads on IO5 are GPIO samples, not bus frames, so they are not counted. Within a verdict class, a design with `instances_real_time` ≥ 1 ranks before one with none; then the worst ratio, packing and host traffic decide as before. A design with one write per step needs 1000 frames/s, so none runs in real time on today's board. The search should favour designs with no per-step writes.
- **Borderline.** A candidate is borderline when only some held-out instances pass the functional verdict, or when all pass it and only some pass the biological one. When the best candidate is borderline, its context and device earn another seed.

## 4. Hardware windows (validation)

**v1 stops at asking.** This is the safe option: AMES never configures, pokes or heals a board, and never takes a lease.

A promotion asks for a window only when all of the following hold:

- the kernel has a hardware path;
- the result came from the measured Pi.Ka device model;
- nodes want the kernel now;
- no other window for the same kernel is waiting;
- fewer than 3 windows are waiting in total.

Otherwise the promotion says why not: `recorded`, `hil_blocked` or `hil_deferred`.

A request (`hil-N`, `awaiting_approval`) contains:

- **A board hint.** This is the live, healthy board with the fewest consumers, together with the number of consumers it has now. Taking a board with consumers is the operator's call. Layers fall back to software by themselves when a board stops being usable, but the plan says to pick a window when there are no consumers.
- **A plan.** At most 45 minutes. Back up `board.json` and `caps.json`. Write the candidate's section codes one decoded bank-A byte at a time, on prescaled clocks. Measure each section's time constant and leak against the simulated design. Heal the board, restore the design and check the gateway heartbeat. Write a hardware provenance record only if the measurement matches.
- **The Pi.Ka safety rules.** At most one decoded byte off design at a time. Never drive IO5. No guessed frame headers or ids. No probing of undecoded bank 01/02 bytes. One-byte pokes on prescaled clocks only. Heal after each window. Watch the temperature. Back up before any change.

To decide: `POST /api/ames/v1/discovery/approvals/{id}` with `{"decision": "approve"|"reject", "note": "..."}`. It needs `ames:control`. Auth-off mode never grants control, so approval always fails there. Approval only records the decision. The operator then runs the window with the Pi.Ka tooling, and the measured record comes back through the record push as `fpaa_hardware`.

**Later (v2, needs the owner's agreement).** An approved window could run itself through the fleet's lease path: an exclusive lease on a slot with zero consumers, heartbeat-gated, cancelled when a consumer appears, restore-and-heal on exit. It could do so only after the Pi.Ka update-stall on prescaled clocks is fixed, and with a hardware watchdog. This is not built.

## 5. Records and the best-known registry

- Kernel designs from discovery are **simulated** results and are always labelled so. A provenance record is `fpaa_hardware` only when it was measured on a chip; this is the record push of section 1.
- `GET /api/ames/v1/discovery/best` is what node orchestrators pull. It returns only working circuits for the use asked (`use=functional` by default; `biological`, `hardware`, `hardware_biological`):
  - `kernels`: the best-ranked working simulated design for each kernel, context and device, with its verdict label, the verdict counts a node rechecks (`devices`, `functional_pass`, `biological_pass`, `violations`), `status`, worst ratio, instances per chip, `working_for` and usefulness (PROPOSED); groups with no working design are listed in `withheld` with the reasons;
  - `hardware`: the best measured rhythm circuit for each orchestrator context (highest reward) among those passing the provenance-log acceptance on a chip, with its board, origin node and `evidence`.
- Nodes recheck every entry with `aarnn_fpaa_orchestrator::working::accept_best_known` (or fetch with `fetch_best_known`). `include=all` returns the best-ranked candidate whatever its verdict, for AMES-internal views only.

## 6. Calibration

`GET /api/ames/v1/discovery/calibration` uses only hardware records. It groups them by board, chip and CAB clock band, and computes for each group:

- the ratio of measured to predicted frequency: mean, spread and last;
- the drift per day: a least-squares slope over at least 3 records spanning at least an hour.

A group is flagged when its mean offset exceeds 2 % or its drift exceeds 0.5 % per day. These are the leak, capacitor-code and clock errors of the device model. They show where the model needs measuring again, and where a board is drifting. Feeding them back into the harness device profile is an open item; for now, recalibration is a person's change to `pika-measured`.

## 6a. Interwoven merging

Owner directive (14 Dec 2026): AMES should periodically check whether several circuits of a similar type would be better combined on a single PCB, interwoven together, with each one selected only by the physics of the incoming stimulus.

The discovery loop does this every few hours (`AMES_INTERWEAVE_EVERY_S`, 6 h by default). The code is in `crates/aarnn-ames-web/src/discovery/interweave/`:

- `mod.rs`: the pass, grouping, verdicts, the combined record, views and metrics;
- `physics.rs`: stimulus signatures and selector design;
- `synth.rs`: the combined netlist;
- `benefit.rs`: parts, area, cost and power;
- `verify.rs`: ngspice verification.

A pass runs on a worker thread, and at most one runs at a time. The request handlers only read its snapshot.

### Modes

The mode follows discovery's mode. `AMES_INTERWEAVE` can lower it but never raise it.

| Mode | What a pass does |
|---|---|
| `off` | Nothing |
| `plan` | Selection physics, synthesis, layout and benefit. It publishes the proposal with its netlist and never runs ngspice or stores a record. |
| `run` | Everything in `plan`, then measures each member alone in ngspice, verifies the combined board, and ingests it when it passes and pays off. Without a SPICE binary, `run` acts as `plan` and says so. |

### 1. Candidates

A record is a candidate only if all of the following hold. Every other record is listed with its reason in `last_pass.exclusions`.

- It passes the functional verdict: within tolerance, healthy, and improved beyond its margin.
- It has a PCB equivalent whose own SPICE check passed.
- It is the record in use for its substrate and context: the newest, the same one capacity planning picks. Superseded records stay out.
- It is not a combined board itself.
- Its circuit is not a duplicate of another candidate's (comment lines ignored).
- The merger can rewrite its netlist. That means element lines and `.model`/`.ic` only, with ideal op-amp sections modelled as `E<section>` lines.

### 2. Groups

- Candidates group by kernel, substrate (hardware and simulated are never mixed), circuit class and op-amp supplies.
- A group holds at most `AMES_INTERWEAVE_MAX_MEMBERS` (default 3). A larger set is sorted by frequency and dealt out in turn, so each group is as widely spaced as the set allows.
- Each membership has a hash: SHA-256 of the algorithm version, the members' body hashes and every knob a decision depends on. A membership already decided is skipped until it changes. Two exceptions:
  - a plan-mode proposal is verified once run mode can verify it;
  - an error (for example a SPICE or layout timeout) is retried up to three times.
- Before any layout or SPICE, the members the design keeps are looked up among the combined records in the store by their sorted body hashes (`interwoven.members[].body_hash`). If they already share a board, made from another group or under other knobs, the verdict is `already_merged`. The same check runs again just before ingest.
- At most `AMES_INTERWEAVE_MAX_GROUPS` groups (default 2) are evaluated per pass.
- A pass cut short by a shutdown records nothing for the groups it did not finish (`cancelled` or `deferred`). It does not count towards the interval, so the next start runs it again.

### 3. Stimulus physics

Every record today is a free-running quadrature oscillator: two integrators, an inverter, regeneration and a diode limiter (`fpaa_rhythm`). It has no input. Nothing about a stimulus can switch such a circuit on or off without changing what it is: gating would turn the pacemaker into a driven resonator, or need an analogue switch.

What a stimulus can do is **capture** it. One passive part, from the shared input `IN` into the summing node of the integrator that carries the limiter, injects a small current. That node is a virtual ground, so the members do not load each other. When the stimulus frequency lies inside the member's lock range (Adler's equation), the member phase-locks to the stimulus. Elsewhere it keeps its own frequency and carries only a small forced response. With `IN` at 0 V (a 10 kΩ termination), every member runs exactly as it was validated.

The selector is the member's own loop, a second-order resonator:

- No switch, multiplexer or controller.
- No passive LC filter either. At 5 to 30 Hz it would need inductors of about a hundred henries, and RC sections alone are too weak (Q at most 0.5).

For each member, with lock half-range λ = Vs/(2·A·R·C·ω) for resistor injection or Vs·C_inj/(2·A·C) for capacitor injection:

- **Required range**: λ_req = 1.25 × (|f_chip/f_pcb − 1| + 2u), at least 0.5 %. The stimulus at the chip's own frequency must capture the PCB equivalent, with twice the measurement uncertainty u. The 1.25 covers component spread.
- **Upper bounds** on λ:
  - **Tolerance**: a captured frequency stays inside the record's tolerance.
  - **Amplitude**: the limiter amplitude rises by at most `AMES_INTERWEAVE_AMPLITUDE_TOL`. The model is 0.42·ln(1 + 2λ/d), with d the regeneration damping and 20 % held back.
  - **Crosstalk**: the other members' loudest stimuli leave at most `AMES_INTERWEAVE_CROSSTALK_MAX` on this member's worse output, with a 1.2 model margin.
- **Margin**: λ_max/(λ_req·s²) must be at least `AMES_INTERWEAVE_MARGIN` (1.25), where s is the level spread: a stimulus may arrive anywhere between Vs/s and Vs·s. The design value is the geometric mean, and the part is rounded to E96 (resistor) or E24 (C0G capacitor).
- **Coupling**: away from lock, a stimulus at r = f_s/f leaves 2λ·r/|1−r²| on the injected integrator's output and 2λ/|1−r²| on the quadrature output. Integration favours stimuli below the member's frequency, so each member gets the coupling that leaves less on its worse output:
  - a member threatened from below is injected through a capacitor, which takes a factor r off and blocks DC;
  - a member threatened from above is injected through a resistor.
- **Signature**: published per member, typed:
  - required, nominal and widest capture bands;
  - the amplitude window that keeps every bound;
  - polarity (zero-mean AC);
  - the DC window (resistor coupling) or "DC-blind" (capacitor coupling);
  - the shortest capturing stimulus (five lock time constants);
  - the selectivity order.

  Selection is by frequency band. The other dimensions are given as windows a stimulus must keep.
- **Pairs**: each pair is checked for:
  - band gap: the widest lock ranges never overlap;
  - predicted leak both ways at the loudest level;
  - a flag for ratios within 3 % of 2:1, 3:1, 3:2 or 4:1, where subharmonic capture is a risk and SPICE decides.

  A member without enough slack is dropped, worst first, while two remain.

### 4. Synthesis

- **One netlist**:
  - in the store's conventions: element lines, ideal op-amp `E` lines, `.model` and `.ic`, so it passes the same sanitiser;
  - every member's core kept element for element, renamed `M<k>_*`;
  - op-amp sections packed back to back into quad packages across members;
  - each member's own decoupling replaced by one 100 nF pair per package;
  - identical `.model` lines shared;
  - every selector part, `RTERM`, and one 2xN header carrying power, `IN` and every output.

  An earlier variant started each member in a fresh package when that cost no extra package. The hub's router gave larger boards that way (1204 against 1083 mm² for two members), so it was dropped.
- **Outputs**: per member. A passive summed output `SUM` is added when every member drives the same runner target (`AMES_INTERWEAVE_SUM=auto`, or `on`/`off`).
- **Shared bias**: none to share. Every integrator's non-inverting input is at ground.

### 5. Benefit

- **Method**: each member's board and the combined board are laid out by the hub's own place and route (`pcb::build_layout`, bounded by `AMES_INTERWEAVE_LAYOUT_TIMEOUT_S`) and priced by its BOM. Power is op-amp quiescent current: 1.4 mA per section, 4 sections per package (spares draw it too), at ±5 V.
- **Rule**: a board is beneficial when it routes with a clean DRC and saves at least `AMES_INTERWEAVE_MIN_BENEFIT_PCT` (15 %) of the parts or of the board area, while costing no more and drawing no more power.
- **Order**: the benefit is assessed before verification, so a board that cannot pay off is never simulated.

### 6. Verification (run mode)

**Runs.** ngspice, with each run bounded by `AMES_INTERWEAVE_SPICE_TIMEOUT_S` and `AMES_INTERWEAVE_MAX_SIM_S`. The stimulus comes from a source with `AMES_INTERWEAVE_SOURCE_OHMS` output resistance into the terminated input. Its EMF is scaled for that load, and the amplitude actually measured at `IN` is reported, so loading is in the result. Settling is at least 20 periods and 8 lock time constants. The window resolves the closest two frequencies by 8 bins.

- **baseline**: each member alone, free-running. This gives its frequency, amplitudes and quadrature, and the amplitude its selector is sized from.
- **idle**: the board with `IN` undriven.
- **capture**: each member at the weakest level of the spread, at the edge of its required band.
- **loud**: each member at the loudest level, at its own frequency.
- **pairs**: two stimuli at once, each at its member's chip frequency. This is the superposition test.

**Tolerances.**

| Check | Pass |
|---|---|
| Idle | Frequency within 0.05 %, amplitude within 1 %, quadrature within 1° of the member alone |
| Captured member | Locked: frequency equal to the stimulus within 2·10⁻⁴, phase against the stimulus steady within 10°. Inside the record's tolerance. Amplitude within `AMES_INTERWEAVE_AMPLITUDE_TOL`, quadrature within 5° |
| Every other member | Frequency within 0.1 %, amplitude within 5 %, quadrature within 5°. The stimulus left on each of its outputs at most `AMES_INTERWEAVE_CROSSTALK_MAX` of that output's full amplitude |

Frequencies come from interpolated rising crossings. Amplitudes and phases come from a Hann-windowed single-frequency transform. Every number is reported per member and per run.

### 7. The combined record

An accepted board becomes a new record of kind `interwoven`:

- `aarnn.kernel = "interwoven"`;
- substrate `fpaa_simulated`: SPICE only, never built;
- its own context, so it never replaces a member as the one in use.

It carries:

- the combined netlist, components and nets (so the PCB, BOM, KiCad and waveform views work on it as on any record);
- a description;
- a passing `spice_check` from the verification;
- an `interwoven` section (schema `ames.interwoven/1`, validated at ingest) holding:
  - the members' ids, content and body hashes, and where their parts went;
  - each member's AARNN kernel portion and runner interface, verbatim (the provenance-log requirement);
  - each member's selection physics and signature;
  - the pair checks, the full verification report and the benefit numbers.

Its behaviour is the lowest-frequency member's and its evidence the weakest member's, so it never claims more than its members. Members are never changed, replaced or deleted. Ranking decides between the board and its members. The waveform view shows each member's primary output.

### Verdicts

| Verdict | Meaning |
|---|---|
| `proposed` | Plan mode: separable and beneficial, published with its netlist |
| `merged` | Verified, beneficial, stored |
| `already_merged` | The members kept already share a combined record |
| `not_separable` | No passive stimulus physics tells the members apart within the margins (reasons per member and pair) |
| `not_beneficial` | Separable, but the board does not save enough (numbers given) |
| `verification_failed` | ngspice does not confirm the design (failures per run and member) |
| `layout_failed` | A board cannot be made (an unplaceable part, no outline fits) or does not route cleanly; the reasons give the routed share, the unrouted nets and the DRC result separately |
| `unsupported` | The netlists could not be combined |
| `error` | Something failed to run (a SPICE or layout timeout, no simulator): retried up to three times |

Each evaluation is also a discovery decision of kind `interweave`, with its reasons. It fires the SSE `discovery` events `interweave_evaluation` or `interweave_merged` (with its evaluation id), and `interweave_pass` once per pass.

Only a record with an `interwoven` section gets the combined board's 2xN header with `IN`. Every other record keeps the 2x3 header, whatever its nets are called; a regression test holds its layout, SVG, BOM and KiCad netlist byte for byte to what they were before combined boards.

### Results on the test circuits

These are the store's own records (`crates/aarnn-ames-web/tests/data`). In both the simulated pair and the hardware pair, the lower member gets a resistor and the upper member a capacitor.

| | Simulated pair (13.41 + 24.97 Hz) | Hardware pair (7.88 + 28.47 Hz) |
|---|---|---|
| Selectors (plan-mode estimates) | 9.76 MΩ; 1.1 nF | resistor; capacitor |
| Predicted crosstalk | 1.76 % / 2.34 % | about 0.76 % / 0.88 % |
| Measured crosstalk, worst | 1.80 % / 2.43 % | 0.75 % / 0.85 % |
| Idle | frequency +0.003 % / −0.000007 %, amplitude and quadrature unchanged | frequency +0.003 % |
| Capture at the band edge, weakest level | locked: frequency error 3·10⁻⁶, phase spread 0.02 to 0.04°; amplitude +11 % / +10 % | locked in every run |
| Loudest level | amplitude +17 % / +21 % | amplitude +18 % / +19 % |
| Both stimuli at once | both locked: phase spread 1.6° / 1.2° | both locked: worst phase spread 0.7° / 0.2° |
| Frequency pull on the other member | at most 0.011 % | at most 0.010 % |

**Benefit.** Both pairs give the same numbers. Two separate boards have 14 parts each, measure 25 × 22 mm (550 mm²), cost £4.76 and draw 56 mW. The combined board has 30 parts, measures 38 × 30.5 mm (1159 mm²), costs £8.72 and draws 112 mW.

| Measure | Saved |
|---|---|
| Area | −5.4 % |
| Parts | −7.1 % |
| Cost | 8.4 % |
| Power | 0 % |

The verdict is **`not_beneficial`**. The pairs are separable and verify, but at the default 15 % threshold one board is not worth it:

- The router needs as much room per part on the combined board as on two.
- The selectors and the termination outweigh the header saved.
- Two three-section loops need two quads either way.

**Larger groups (layout probe).**

| Members | Board | Separate boards | Routing |
|---|---|---|---|
| 3 | 55 × 33 mm (1815 mm²) | 1650 mm² (−10 %) | Routes |
| 4 | 63.5 × 48.5 mm | | Did not route completely: 96 % after 140 s |

Hence the default of 3 members.

**Non-separable pair.** The two Organise rhythms (7.88 and 8.44 Hz, 7 % apart) are rejected as `not_separable`. Forced onto one board with the smallest capturing lock ranges, ngspice shows 11.3 % and 14.7 % crosstalk and no lock (phase spread 12 to 16°), as the design predicted.

### Limits

- **Free-running oscillators only.** Driven circuits (low passes) are `not separable`: each responds to every stimulus in its passband, and their passbands are nested. A driven class with disjoint passbands (band passes) would need its own selector design.
- **Ideal op-amps.** Verification uses ideal op-amps (gain 10⁶) and the records' own limiter models. Amplitude on the PCB is the limiter's, not the chip's.
- **Benefit depends on the router.** The hub's autorouter decides the area. A better placer, or members with more shared parts, would change the verdicts, and the pass re-evaluates when the algorithm version or knobs change.
- **Small lock ranges lock slowly.** A member with a small required range at a low frequency can need more simulated time than `AMES_INTERWEAVE_MAX_SIM_S`. That is reported as an `error` and retried, and it can be raised.
- **Never built.** The combined board is SPICE only; building and measuring one is a person's decision.

## 7. Interfaces

### Slurm (`AMES_DISCOVERY_PROVIDER=slurm`)

- **Room.**
  - `squeue -h --partition=P -t PENDING -o %i|%j`: pending jobs not named `ames-disc-*`. If any are pending, AMES does not submit. If they wait longer than the yield time, AMES cancels its own jobs.
  - `sinfo -h -N --partition=P -o %N|%T|%m`: only IDLE nodes on the owner's allow-list (`AMES_DISCOVERY_SLURM_NODES`) with enough memory, and not under memory pressure. **An empty allow-list refuses every submission.** At least `AMES_DISCOVERY_SLURM_MIN_IDLE` (1) allowed nodes must be idle. Gail's dispatcher also takes only IDLE nodes, so the owner reserves capacity for it by leaving nodes off the allow-list.
- **Submit.** `sbatch --parsable --partition=P --job-name=ames-disc-<task> --nice=5000 --nodelist=<node> --cpus-per-task=C --mem=<M>M --time=<T> --chdir=<dir> --output=<dir>/job.log --export=NONE --wrap "exec nice -n 19 'ames' …"`. Nice only orders processes inside one cgroup: the node gives Slurm's job step scope a CPU weight of 1 as well (swarmhpc `ames_web` `discovery_node.yml`), so jobs yield to the model servers beside them.
- **Poll.** `squeue -h -j ID -o %T`, then `scontrol show job ID` (there is no accounting database). Cancel with `scancel ID`.
- **Requirements (owner).**
  - The hub's service user must exist with the same UID on the submit host and the compute nodes, and needs munge.
  - The work directory must be shared storage that the hub can read.
  - `ProtectSystem`/`ProtectHome` in the ames-web unit must allow the Slurm binaries, the munge socket and the work directory.
  - The `ames` binary must be on the nodes' path or set with `AMES_DISCOVERY_AMES_BIN`.

### Local (`AMES_DISCOVERY_PROVIDER=local`)

For a single host or for tests. It runs one job at a time under `nice -n 19` with an address-space limit of twice `AMES_DISCOVERY_MEM_MB`.

### Capacity signals

- **Prometheus** (`AMES_DISCOVERY_PROMETHEUS_URL`, optional `AMES_DISCOVERY_PROMETHEUS_TOKEN_FILE`): `ALERTS{alertstate="firing",alertname=~"HostMemory.*|HostOomKills"}`. Hosts with a firing alert get nothing. If Prometheus cannot be reached, the gate stays closed while signals are required. Through the ingress this needs a Customers bearer with `prometheus:observe`.
- **NMC (specified, not built).** `GET /api/v1/hosts/health` (or its equivalent), giving per host: `reachable`, `ipmi_state`, `maintenance` and `recent_restart_unix_s`. AMES would exclude hosts that are in maintenance, were restarted in the last hour, or are unreachable. Claim: `nmc:observe`.
- **Tracey (specified, not built).** `GET /api/status/hosts`, giving per host: `anomaly_score`, `quarantined` and the active response. AMES would exclude quarantined hosts and hosts with a score above the policy threshold. Claim: `tracey:observe` (Tracey's auth must be on before this surface is used).

Both would join `pressure_hosts` and change nothing else.

### Gail adviser (off without a token)

- **Configuration.** `AMES_GAIL_URL` and `AMES_GAIL_TOKEN_FILE`; both are required.
  - The model is `gail-auto`, or `AMES_GAIL_MODEL`.
  - At least `AMES_GAIL_MIN_INTERVAL_S` (3600 s, never below 300) between calls.
  - At most `AMES_GAIL_MAX_PER_DAY` (12) calls a day.
  - After a failure, it backs off for 6 hours.
- **Low priority.** Before each call, AMES reads `GET /v1/status/orchestration`. It calls only when the dispatch load is at most `AMES_GAIL_MAX_LOAD` (0, meaning idle). This never takes capacity from the trading advisers or the shared-brain mirror.
- **Request.** `POST /v1/chat/completions` with `workflow: "ames_design_batch"`, `role: "planner"` (Gail keeps only providers that declare the requested role; the estate's providers declare `general`, `planner`, `reviewer`, `researcher` and `assistant`), `request_category: "ames_design"`, `response_format: json_object`, `max_tokens` 1200 and `max_candidates: 1`. This lands in the Solver pool, not the trading pool. A prompt that contains any of Gail's trading-classifier words is never sent. A degraded answer is discarded.
- **What it may do.** It may critique the front and propose up to 3 new parameter contexts inside the registry's bounds. Each proposal is simulated like any other context before it counts. Out-of-bounds proposals are refused and listed. Its text is shown as "LLM commentary", never as evidence.
- **Credential (owner).** Gail has no `gail:use` claim; its auth is a static `api_tokens` list. Add an entry, for example `client_id: ames-discovery` with scopes `["llm", "status"]`, and give the hub the token in a file readable only by its user. AMES does not create it.

### Conductor (off without a token)

- **Configuration.** `AMES_CONDUCTOR_URL` and `AMES_CONDUCTOR_TOKEN_FILE`; `AMES_CONDUCTOR_HUMAN_TAG` defaults to `human-only`.
- **Request.** For each waiting hardware window, AMES sends `POST /api/v1/work-items` with:
  - status `on_hold`, `execution_approved: false`, `admin_override: false`, `verification_required: true`;
  - tags `ames`, `hil-window` and the human tag;
  - the plan and safety rules;
  - `dedupe_key: ames-hil:<id>`.

  It makes up to 3 attempts. The approval in AMES stays the source of truth.
- **Policy (owner).** Conductor's AI review approves items automatically unless a policy keyword blocks them. Add the human tag to `blocked_action_keywords`, so that only a person can approve these. Conductor's API takes an admin token today; a token scoped to creating work items would be better. AMES does not create it.

### Pool and fleet

AMES reads the fleet's heartbeats and demand reports in-process, through the hub's capacity view. It writes nothing to boards or leases.

## 8. Safety rules

- Off by default. `plan` never submits.
- Nothing on the request path waits for the loop. Every external command has a 15 s timeout, and HTTP calls have 10 to 120 s timeouts. Gail and Conductor calls run in the background.
- Cluster work is capped: `nice` 5000 in Slurm and `nice` 10 inside the job, the memory cap, `cpus`, the time limit and the daily budget. It runs only on owner-allowed, idle nodes free of memory alerts, leaves a minimum number of nodes idle, and yields to waiting users.
- Gail training and the shared brain come first. AMES consults Gail only when it is idle, never uses trading words, and never sends more than 12 calls a day.
- No hardware action without a person. v1 never runs hardware at all.
- Interweaving never changes or deletes a member record, never builds anything, and runs at most one bounded pass at a time off the request path.
- Every decision is logged with its reasons: queued, submitted, deferred, result, promotion, adviser, approval.
- Simulated results are labelled simulated, and a functional-only design is never labelled biological.
- The loop creates no credentials and never reads any other service's secrets.

## 9. Rollout

1. Merge the record-push PR. Redeploy the AARNN pool nodes. Check `circuits_pushed` and the hub's circuit count, and check that duplicates are reported for records copied earlier.
2. Merge the discovery PR. Set `AMES_DISCOVERY=plan` on the hub. Check the Discovery tab: the priorities follow live demand, and the queue makes sense.
3. Owner: Slurm prerequisites (fixed UID, munge, shared work directory, unit hardening, node allow-list). Then set `AMES_DISCOVERY=run` with `max_concurrent=1` and `max_jobs_per_day=6`, and watch it for a week alongside Gail training.
4. Owner: a Prometheus token, then remove `AMES_DISCOVERY_REQUIRE_SIGNALS=off` if it was used.
5. Owner: a Gail `api_tokens` entry, then the adviser.
6. Owner: the Conductor human-only keyword and a token, then Conductor filing.
7. Later: the NMC and Tracey signals; folding calibration into the device profile; the v2 automatic hardware window (needs the owner's agreement and the Pi.Ka update-stall fix).

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `AMES_DISCOVERY` | `off` | `off`, `plan` or `run` |
| `AMES_DISCOVERY_TICK_S` | 30 | Loop period |
| `AMES_DISCOVERY_REGISTRY` | built in | Kernel registry file |
| `AMES_DISCOVERY_WORK_DIR` | `<state dir>/discovery-jobs` | Job directories (shared storage for Slurm) |
| `AMES_DISCOVERY_IMPORT_DIRS` | unset | Directories of hand-made runs (`*/digest.json`) |
| `AMES_DISCOVERY_PROVIDER` | `none` | `none`, `local` or `slurm` |
| `AMES_DISCOVERY_AMES_BIN` | `ames` | Harness binary |
| `AMES_DISCOVERY_CPUS` / `_MEM_MB` / `_TIME_LIMIT_S` | 4 / 4096 / 1800 | Per job |
| `AMES_DISCOVERY_DEVICE_SEEDS` | 8 | Held-out device instances per run |
| `AMES_DISCOVERY_MAX_CONCURRENT` / `_MAX_JOBS_PER_DAY` | 1 / 24 | Budgets |
| `AMES_DISCOVERY_SLURM_PARTITION` | `compute` | |
| `AMES_DISCOVERY_SLURM_NODES` | empty (refuse) | Allowed nodes, comma-separated |
| `AMES_DISCOVERY_SLURM_NICE` / `_MIN_IDLE` / `_YIELD_S` | 5000 / 1 / 60 | |
| `AMES_DISCOVERY_SLURM_BIN_DIR` | `PATH` | Directory of the Slurm commands |
| `AMES_DISCOVERY_REQUIRE_SIGNALS` | on | Refuse to submit without a working capacity signal |
| `AMES_DISCOVERY_PROMETHEUS_URL` / `_TOKEN_FILE` | unset | Memory alerts |
| `AMES_GAIL_URL` / `AMES_GAIL_TOKEN_FILE` | unset | Adviser (both required) |
| `AMES_GAIL_MODEL` / `_MIN_INTERVAL_S` / `_MAX_PER_DAY` / `_MAX_LOAD` | `gail-auto` / 3600 / 12 / 0 | |
| `AMES_CONDUCTOR_URL` / `AMES_CONDUCTOR_TOKEN_FILE` / `AMES_CONDUCTOR_HUMAN_TAG` | unset / unset / `human-only` | Human-only work items |
| `AMES_INTERWEAVE` | follows `AMES_DISCOVERY` | `off`, `plan` or `run`, capped at the discovery mode |
| `AMES_INTERWEAVE_EVERY_S` | 21600 | Pass interval (at least 60) |
| `AMES_INTERWEAVE_MAX_MEMBERS` / `_MAX_GROUPS` | 3 / 2 | Members per group (2 to 6), groups evaluated per pass |
| `AMES_INTERWEAVE_CROSSTALK_MAX` | 0.05 | Largest stimulus response left on another member's outputs (fraction of full) |
| `AMES_INTERWEAVE_MIN_BENEFIT_PCT` | 15 | Parts or board area that must be saved |
| `AMES_INTERWEAVE_AMPLITUDE_TOL` | 0.30 | Largest amplitude change of a captured member |
| `AMES_INTERWEAVE_LEVEL_SPREAD` / `_MARGIN` | 1.1 / 1.25 | Stimulus level spread; lock-range slack required beyond it |
| `AMES_INTERWEAVE_STIMULUS_V` / `_SOURCE_OHMS` | 1.0 / 1000 | Nominal stimulus (V peak at `IN`); source resistance used in verification |
| `AMES_INTERWEAVE_SPICE_TIMEOUT_S` / `_MAX_SIM_S` / `_LAYOUT_TIMEOUT_S` | 60 / 60 / 120 | Bounds per ngspice run, simulated time per run, per layout |
| `AMES_INTERWEAVE_MAX_ATTEMPTS` | 3 | Retries of a membership that errored |
| `AMES_INTERWEAVE_SUM` | `auto` | Summed output: `auto` (members drive the same target), `on`, `off` |

## Endpoints

- `GET /api/ames/v1/discovery` returns the mode, configuration, gates, priorities, queue, running and finished tasks, decisions, promotions, approvals, proposals and adviser notes.
- `GET /api/ames/v1/discovery/fronts` returns the ranked working candidates for each kernel, context and device (`include=all` for every candidate).
- `GET /api/ames/v1/discovery/best` returns the best-known registry: working circuits only (`use=`, `include=all`).
- `GET /api/ames/v1/discovery/calibration` returns measured over predicted, and drift.
- `GET /api/ames/v1/discovery/registry` returns the kernel registry in use.
- `GET /api/ames/v1/discovery/interweave` returns interwoven merging: mode, configuration, the last pass (candidates, exclusions with reasons, groups and their status), recent evaluations with selection physics, verification and benefit numbers, verdict counts, combined records and limits. The overview carries a short `interweave` section.
- `POST /api/ames/v1/discovery/approvals/{id}` records approve or reject, and needs `ames:control`.
- The SSE `discovery` event fires on queue, task, result, gate, adviser, approval and interweave changes.
- Metrics: `ames_discovery_mode`, `ames_discovery_tasks{state}`, `ames_discovery_results_total`, `ames_discovery_approvals_waiting`, `ames_discovery_adviser_calls_today` and `ames_discovery_kernel_tier{kernel}`.
- Interweave metrics: `ames_interweave_passes_total`, `ames_interweave_last_pass_unix_s`, `ames_interweave_in_flight`, `ames_interweave_memberships{verdict}`, `ames_interweave_merged_total`, `ames_interweave_candidates` and `ames_interweave_groups`.

The Discovery tab in the AMES web UI shows all of this. It refreshes every 10 s at most and keeps the reader's place.
