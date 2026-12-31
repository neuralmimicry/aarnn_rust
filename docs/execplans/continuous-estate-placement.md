# Place every network continuously across the estate: cost-based moves, live owner migration, no pins

This ExecPlan is a living document maintained under `.agent/PLANS.md`. It is
the production-path (layer-sharded `Runner`, D7 owner backups) counterpart of
`intelligent-sharding-and-network-migration.md`, and it does not enable any
behaviour early: every proactive action ships off or in shadow mode first.

## Purpose and observable outcome

The owner's directive, 22 Dec 2026, verbatim:

> ensure continuous automated intelligent pro-active placement of neural
> networks and their shards and sub-shards across the entire hardware estate.
> do not pin services, all should be able to relocate according to demand,
> resources, and latency

What prompted it (21-22 Dec, the #194 rollout):

- gpu-a refused BANC's owner load. The modelled import peak was 46,095 MB; gpu-a
  could allocate 15,960 MB inside its 24G/28G cap.
- BANC then went to cpu-e, beside the shared brain's layer 0 owner. cpu-e's
  import peaked at about 53 GB of worker memory. The steady state is a few GB.
- Beside BANC, layer 0 slowed from 299 to 275 steps/min (about 8 %). BANC runs
  about 25 % slower than it did on gpu-a. Gail was unaffected (0 rejected).
- That was the right safe outcome, but it was reactive. Nothing will move BANC
  off layer 0's node when room appears elsewhere: today's placement is sticky
  (`preserve_sharded_node_assignments_with`), owners move only when a node
  fails or refuses, and layers can be pinned.

When this plan is complete:

1. **No pins.** No network, layer or warm copy is pinned. The orchestrator
   places everything, re-evaluates the estate every minute, and moves
   owners and warm copies when the measured benefit clears hysteresis. The
   only manual override is an estate-wide (or per-network) *freeze*.
2. **Proactive, cost-based placement.** Placement follows memory headroom
   (import peak and steady state), measured step rate and CPU contention,
   peer latency weighted by spike traffic, and demand (Gail mirror traffic,
   NAO frames, user sessions). Gail comes first: no decision may slow the
   shared brain's Gail path to help another network.
3. **Live owner moves that block nothing else.** An owner moves while it keeps
   stepping. The target loads a warm copy, catches up, and takes over at a
   fenced, atomic cutover. Only the moving network pauses, and only for the
   cut. No worker process restarts. A failed move rolls back to the old
   owner, which keeps its state until the new owner is verified.
4. **Sub-shards.** A network or layer that fits no single node is split, and
   each node holds only its own share of the state (through the Pi 5 plan's
   streaming load M3 and sub-layer shards M4; see the sub-shard section).
5. **Import peak is a first-class constraint.** Placement admits a move by
   its import peak, not its steady state. The model is reconciled with
   measurement (46 GB modelled vs 53 GB measured on cpu-e), and the peak is
   cut.
6. **Explained decisions.** Every decision (move, stay, refuse, roll back,
   freeze) is logged once, when it changes, with its inputs and reason. It is
   also visible in `GetSystemStatus`, the web UI's `/api/status`, `/metrics`
   and MCP tools, in plain English.
7. **Proof.** An estate placement simulator, using the real estate's
   shapes, shows no flapping, no out-of-memory, and Gail's path never
   degraded, before anything moves in production.

## Specification authority and traceability

Authority: `docs/specifications/distributed-whole-brain-emulator-v1.1.md`.

| Spec | What this plan implements on the production path |
|---|---|
| 4.3 | Nodes report measured capacity, current load, GPU, node class and peer latency; decisions use measured effective capacity, not core counts. |
| 5.3 | Weighted multi-term cost, with hysteresis, minimum residence time, migration cost and a material-benefit threshold. Weights are configuration with safe defaults, and they are shown in the explanations. |
| 5.4 | Each move is a versioned decision with an owner term; workers and the relay reject a stale term. |
| 10.5 | During a cutover, inputs and spikes are buffered within a bound or rejected before admission, never dropped silently. |
| 11.1, 11.2 | A work-conserving policy, fed by per-network and per-node observations. |
| 11.3 | A deterministic, explainable baseline predictor (EWMA mean and variance) behind a trait. |
| 11.5 | Decision records hold their inputs, reason, old and new values, policy version and rollback condition. |
| 11.6 | Gail first: the protected class is a constraint, not a weight. |
| 11.7 | GPU-aware placement where a kernel has a validated GPU path. |
| 15.1 | An owner term for each (network, layer) acts as the fencing token on this path. |
| 15.8 | Live migration: reserve, cut, transfer, catch up, fence, cut over, verify, then release or retain. Migrations are rate-limited. |
| 15.9 | Warm copies are anti-affine to their owners, and any unmet redundancy is reported. |
| 16.8 | Status and live data. |
| 21.8 | Scheduler validation. |
| IT-DIST-007, CT-009, CT-010 | Analogues on this path: live repartition; destination failure before cutover; source failure after cutover. |

Invariants:

- **INV-001 and INV-014** (one writer per shard): the owner term, and the
  source pausing before the target is promoted.
- **INV-007** (no silent drop): bounded buffering, with counted rejection
  before admission.
- **INV-010** (unrelated brains do not wait): only the moving network ever
  pauses.

Limits recorded rather than hidden:

- The `Runner` path has no causal write-ahead log, so spec 15.8 steps 4-5
  (stream the log, fast-forward) are not available here.
- Catch-up is therefore a state cut (v1 full, v2 delta) of the
  fast-biological kind, not a deterministic-reference replay. This is Decision
  D5.
- The stable executor's fenced migration (`placement_controller.rs`,
  `placement_registry.rs`) stays the reference, and this plan's decision
  records are shaped so they can map onto it later.

Related plans:

- `rpi5-cluster-viability.md`:
  - M1, copy discipline;
  - M3, streaming state and the streaming shard load;
  - M4, full-biology sub-layer shards;
  - M5, routed spikes.
- `intelligent-sharding-and-network-migration.md`: stable-executor planner,
  controller and registry.
- `phase-05-multi-brain-scheduler.md` and `phase-06-durability-and-recovery.md`.

## Prerequisites and phase boundary

Already in place:

- **#194**, the oversize-load guard:
  - a worker refuses a load that will not fit beside the networks it runs, and
    reports `LoadRefusal`;
  - no placement is made where a load cannot fit;
  - an owner load evicts warm copies first;
  - the estimate floor is 8 times the payload.
- **#193**: the sparse production load and the size model with morphology
  terms.
- **#192**: read speed.
- **D7**: central owner backups, the restore catalog and load-source records.
- **The autoscale capacity policy** (`NM_AUTOSCALE`, off by default), with its
  stop-copy-start handoff.
- **step_watch**.

Rollout state on 22 Dec:

- #194 is rolled out everywhere.
- **The layer pins are already gone from production.** swarmhpc #452 removed
  `continuum_tenant_aarnn_layer_pins` and `NM_ORCHESTRATOR_LAYER_PINS` on
  22 Dec at 17:22Z. Only the orchestrator restarted, and the placement did not
  change. This happened ahead of M4.
- `NM_AUTOSCALE` and `NM_AUTOSCALE_PINNED_NETWORKS` are not set anywhere in
  production, so the M0b handoff bug is latent, not live. It is still fixed,
  test first, before autoscale or M6 reuse the handoff.

The coordinator owns the deploy side:

- the control plane's `nodeSelector` on cpu-f, which remains. What ties the
  control plane to cpu-f is its advertised host-network address, not storage
  (see G). Relocating it is the coordinator's part of M10;
- every rollout.

This plan's agent changes no production host.

Phase boundary: this plan ends when proactive placement and live owner moves
are on in production for every network (the shared brain included), pins are
removed from the code, sub-shard placement is integrated with the Pi 5 plan's
M3/M4, and the acceptance evidence below is recorded. Cutting over to the
stable executor is out of scope.

## Scope

1. Pins become a deprecated compatibility input, logged as deprecated. There
   is a freeze switch, and no new pin mechanism. Pins are removed from the code
   after the rollback window.
2. Proactive rebalancing of owners and warm copies, by cost, with hysteresis,
   a minimum benefit, minimum residence, cooldowns and a global rate limit.
   Gail comes first.
3. A live owner migration protocol on the `Runner` path:
   - one migration per network at a time, and a global limit;
   - no worker restarts;
   - rollback;
   - crash-safe orchestrator state.
4. Sub-shards: the audit (below), and placement of sub-shards once the Pi 5
   plan's M3/M4 provide shard-local state.
5. Import peak: reconcile the model with measurement, cut the peak, and admit
   moves by it.
6. Estate-wide, GPU-aware placement in the compute order cpu-x > gpu-x > llm-host >
   pi-x > ctl-host, as a preference and never as a pin.
7. Decision reporting through logs, status, metrics and MCP.
8. Fix the per-pass log spam. This is M0 and in review now.

## Non-goals

- No new pin or "home node" mechanism, and no hard compute-order rule.
- No reduction of fidelity, depth, neuron count or kernels to make a network
  fit or run faster (spec 11.4; biomimicry rule). A network that does not fit
  gets more nodes.
- No neuron budgets, sampling or subsets at import.
- No change to the Gail mirror hold, and no Gail latency traded for anything.
- No deploys, restarts or production changes by this plan's agent. Production
  restarts follow the quiet-restart policy and the coordinator.
- No replacement of the stable executor's migration controller. No
  multi-tenant quota scheduler beyond the protected (Gail) class; that
  belongs to phase 5.

## Repository orientation

Discovered on 22 Dec 2026 on origin/main 932348fe.

- **Build.** A single crate `aarnn_rust` (Rust edition 2024), plus `crates/`.
  The proto is `proto/distributed.proto`, generated by `build.rs`.
- **Commands.**
  - Check: `cargo check --locked --all-features --lib --bins --tests`.
  - Unit tests: `cargo test --locked --all-features --lib -- <filters>`, with
    `NM_DISABLE_OPENCL=1` on the laptop.
  - Format: `rustfmt --edition 2024 <file>`.
  - Laptop builds run one at a time through
    `~/.cache/aarnn-coordinator/cool-run`. Long suites run on gpu-b's capped
    slice (`~/flyc-remote/bin/fly-run`).
- **Orchestrator placement** (`src/distributed.rs`):
  - `DistributedNode::rebalance_networks` → `rebalance_networks_locked` runs
    every 10 s (the orchestrator loop in `src/main.rs`), on heartbeat
    topology changes (`needs_rebalance`), on joins and on evictions. It is
    event-driven and not cost-driven.
  - For each network there are two paths:
    - single node: pin, IPC owner, `placement_override` or
      `choose_single_node_target`;
    - sharded: the sticky `preserve_sharded_node_assignments_with` keeps a
      complete map while D7 restores are on and `NM_PLACEMENT_REPLAN_ON_GROWTH`
      is off; otherwise `plan_active_layer_assignments` runs the planner in
      `src/hierarchical_sharding.rs`.
  - Warm copies: `ensure_selected_targets_represented`, and
    `drop_warm_copies_without_room` (#194).
  - Loads are planned by `plan_backed_node_load` → `plan_load` in
    `src/central_backup.rs`.
- **Memory admission.**
  - `src/node_loads.rs`: the budget is 80 % of the headroom above the memory
    pacer's Warn band; `Admission {Start, Wait, Refuse}`; `acquire_beside`.
  - `src/node_sharing.rs`: protected and large networks, `Room`,
    `Preference`, `refusal_holds`, `fits_alone`.
  - `src/runner.rs`: `worker_load_peak`, with a floor of 8 times the payload
    (`NM_LOAD_PEAK_PAYLOAD_MULTIPLE`), and `estimate_runner_bytes`.
- **Pins and affinities that move nothing.**
  - `LayerPins` (`NM_ORCHESTRATOR_LAYER_PINS`): `apply_layer_pins`,
    `pin_refused`, `pin_available`.
  - Autoscale's own list, `NM_AUTOSCALE_PINNED_NETWORKS`.
  - The IPC owner affinity (`ipc_owner_id`).
  - Sticky layer maps.
- **Autoscale** (`src/autoscale.rs`):
  - `CapacityPolicy::evaluate` is pure and supports dry-run. Minimum residence
    is 60 s, there is a cooldown, and recent events (64) appear in status and
    `/metrics`.
  - The glue is `DistributedNode::migrate_network`: pause through
    `StreamNetworkSnapshot{pause_for_handoff}` → validate → held payload →
    `placement_override` → rebalance → `confirm_handoff_landed`, which rolls
    back after `NM_HANDOFF_LAND_TIMEOUT_S`, 180 s.
  - It moves whole single-owner networks only.
- **Durability** (`src/central_backup.rs`):
  - `OwnerBackupStore`: owner backups every 900 s, warm copies refreshed every
    1800 s, 2 generations.
  - Load-source records, persisted through `dirty_load_sources`.
  - Forced restores.
  - Backup jobs: `start_owner_backup` and `finish_owner_backup`, which can be
    triggered on demand.
- **Worker** (`src/distributed.rs`, `src/layer_shard.rs`):
  - `LoadNetwork` carries `layers` and `redundant_layers`. An empty payload is
    a placement-only change, and that is how a warm copy is promoted.
  - Warm copies are not stepped; `install_warm_copy_refresh` refreshes them.
  - A worker owns a contiguous range of whole layers
    (`layer_range_for_active_layers`, min..max+1).
  - Cross-layer state comes in through `stage_remote_layer`.
  - Spikes are relayed through the orchestrator's `stream_spikes`.
  - The web UI gateway sends Gail mirror input to the orchestrator address
    (`src/bin/web_ui.rs`, `send_aer_batches`).
- **Signals today**:

  | Signal | Today | Gap |
  |---|---|---|
  | Memory | `Resources` 48-52 (RSS, limit, headroom, pressure), `loads_running`, `load_bytes_running`, `load_refusals` | None. Used. |
  | CPU | `capacity_score`, `load1`, `cpu_usage`, node `avg_step_time_ms`; per network `compute_ms`, `steps`, `step_gap_p99_ms` | Per-network rates feed autoscale only; steps/min exists only in the step_watch log. |
  | Latency | Transport EWMAs, local to the orchestrator | No peer RTT probe. Stream timing is enqueue time only. |
  | Spike traffic | `spike_out_bytes_total` and `spike_out_bytes_per_s` (57, 58) | Never read. No per-layer counter. |
  | Gail demand | `/internal/llm-mirror/activity` in the gateway (`mirror_activity.rs`) | Never reaches the orchestrator. |
  | NAO and sensory demand | Worker-local ingress | Not reported. |
  | Sessions | None | No count. |
  | GPU | `num_gpus` (4), only through Tracey | No native detection. |
  | Node class | None | The compute order exists nowhere in code. |

- **Status surfaces**:
  - `GetSystemStatus` (gRPC);
  - the web UI's `/api/status`;
  - management gRPC `PlanPlacement` and `ApplyPlacement` (feature
    `management_v1`, stable path);
  - `/metrics` when `NM_AUTOSCALE_METRICS_ADDR` is set.

  **No MCP endpoint exists anywhere in aarnn_rust** (searched 22 Dec).
- **Stable path, reference only.** `placement.rs`, `placement_controller.rs`
  (`AutomaticPlacementPolicy`: minimum residence, minimum improvement,
  maximum concurrent migrations, migration byte budget),
  `placement_registry.rs`, `placement_automation.rs` and `stable_executor_*`.
  Its kernel is a reference integer kernel and cannot run the `Runner`
  biology.
- **neuron_shard.rs** (`NM_BODY_SHARDS`): env-driven lock-step neuron-range
  groups, with a star topology and no failover. The orchestrator does not
  place them.
- **Test fixtures.** In `distributed.rs` tests: `sharing_orchestrator`,
  `sharing_worker`, `register_held`, `placed_on` and `queued_moves`. In
  `central_backup_tests`: `orchestrator_with_backups`, `register_network`,
  `deliver_load` and `backup_owner`.

## Architecture and safety constraints

### A. Three separate questions

1. **Admission (hard): can this node hold this load now?**
   - Answered by the #194 budget, the import-peak model and refusals.
   - Cost never overrides it.
   - A move is admitted by its *import peak* plus what the node already runs
     and has queued.
2. **Objective (soft): where should it run?**
   - The cost model in B.
3. **Gate: may it move now?**
   - Minimum residence, sustained benefit, minimum benefit, cooldowns, the
     global rate limit, freeze, Gail first, and whether a migration is
     already in flight.

This is the same split as `placement.rs` / `placement_controller.rs` on the
stable path: the planner says whether a plan fits, and the controller says
whether automation may apply it now.

### B. Cost model

The model works per placement unit: a network's layer group today, and a
sub-shard after M9. Every term is normalised to "milliseconds of a step
lost, per minute" or something comparable. Weights come from
`NM_PLACEMENT_WEIGHTS` (JSON), with safe defaults, and appear in every
explanation.

- **C_mem, memory pressure.** A convex penalty on the node's
  headroom-after-placement over its limit. It is zero above 30 % headroom and
  rises steeply towards the #194 budget. Steady bytes count for residence; the
  import peak counts only for feasibility (admission). Warm copies count at
  their steady size.
- **C_cpu, predicted step time.**
  - Base: the network's measured step time on this node, or, if not yet
    measured, a node-class factor learned from other networks.
  - Measurement: an EWMA of `compute_ms` per step and steps/min from
    step_watch, per (network, node).
  - Contention: multiplied by a factor learned from the co-resident networks'
    compute share over the node's cores and `load1`.
  - The 22 Dec data point: layer 0 runs 8 % slower beside BANC on cpu-e, and
    BANC runs 25 % slower on cpu-e than on gpu-a.
- **C_lat, latency weighted by traffic.**
  - Inter-layer traffic: the sum over cross-node layer edges of bytes/s
    times the RTT between the two nodes.
  - The I/O path: the RTT between the relay (the orchestrator) and the owner
    of the I/O layers, times the input demand.
  - Gail's spikes go through the orchestrator, so the orchestrator's host is
    part of the shared brain's latency.
- **w_n, demand weight.**
  - Gail mirror requests per minute, and accepted and rejected counts.
  - NAO and sensory frames per second.
  - Web UI viewers.
  - A protected network keeps a weight floor whatever the demand.
- **C_class, compute-order bias.**
  - A small additive tie-break, in the order cpu-x < gpu-x < llm-host < pi-x <
    ctl-host.
  - Eligibility: a node class is eligible only when the unit's import peak
    fits it.
  - GPU bonus: given only where the unit's kernels have a validated GPU path.
    A GPU is never required.
- **C_move, cost of moving.**
  - The parts: transfer bytes over the measured bandwidth, the predicted
    import time, the co-resident slowdown during the import, and the
    expected cutover pause.
  - Amortised over the residence horizon H (default 6 h).

The proposal rule: move unit u from node a to node b when

    benefit = w_n·(C_cpu + C_lat)(a) + C_mem(a) + C_class(a)
            − [w_n·(C_cpu + C_lat)(b) + C_mem(b) + C_class(b)]
            − C_move(a→b)/H
            − Σ_m Δcost_m(b)      (slowdown of every unit m already on b)

is greater than max(min_abs, min_rel × current), with min_rel = 15 % by
default, **and** the benefit has held for `NM_PLACEMENT_SUSTAIN_S` (600 s)
on smoothed inputs.

**Gail first is a constraint, not a weight:**

1. A move of any other network is rejected if it predicts a protected
   network (`NodeSharing.protected`, the shared brain) will be slower, or its
   Gail-path latency higher, by more than ε (2 %). The prediction is based on
   measured contention. This applies to both the import transient and the
   steady state.
2. A move that takes load *off* a protected owner's node is preferred. For
   example, BANC leaving cpu-e gives layer 0 back its 8 %.
3. A protected network moves only for its own benefit. It moves only when a
   cut it can afford is available (the v2 delta cut, below) and Gail's mirror
   has been quiet for `NM_PLACEMENT_PROTECTED_QUIET_S`. Gail's
   accepted/rejected counts and latency are recorded before and after the
   move.

**The reactive-admission exception (decision 2).** A network may stay
beside a protected owner and slow it by more than ε only as a last resort:
when no other eligible node can admit its import peak, as with BANC beside
layer 0 at −8 %.

- It raises an alert. The alert is deduplicated and repeats only when its
  inputs change.
- The policy proposes leaving as soon as any eligible node without a
  protected owner can admit the peak. In shadow mode this shows as a "would
  move".
- This does not weaken rule 1. A *proactive* move that puts a network beside
  a protected owner and slows it by more than 2 % stays forbidden.

The 22 Dec case, worked through:

- **Today.** No node but cpu-e can hold BANC's 46 GB import peak, so the
  policy records "BANC stays on cpu-e: no other node can hold its 46,095 MB
  import peak; layer 0 is 8 % slower beside it" and does not move it.
- **Later.** Once the import peak falls (M7), or a node gains room, the
  same pass proposes the move and the gate lets it through.

### C. Hysteresis and anti-flap rules

- **Minimum residence** per unit after any move:
  `NM_PLACEMENT_MIN_RESIDENCE_S`, default 1800 s.
- **No return within 6 h.** A move back to the node a unit left inside 6 h
  needs twice the benefit threshold.
- **Backoff after a failure.** A failed or rolled-back move puts the network
  into an exponential backoff, from 30 min to 6 h.
- **Concurrency.**
  - Estate-wide, at most `NM_PLACEMENT_MAX_CONCURRENT` migrations (default 1).
  - Each node runs one inbound import at a time (`node_loads` already
    serialises imports).
  - A token bucket allows `NM_PLACEMENT_MOVES_PER_HOUR` moves (default 4).
- **Smoothing.** Inputs are EWMAs over at least 5 min. Growth bursts and
  import transients are excluded from step-time learning: a network that is
  importing does not count.
- **Modes.** `NM_PLACEMENT_PROACTIVE=off|shadow|on`, default `shadow` at the
  first release. `shadow` logs and reports the decisions and acts on none.
- **Freeze.**
  - Set by `NM_PLACEMENT_FREEZE=1`, or by a control-level management or MCP
    operation (estate-wide or per network).
  - It stops proactive moves only. Failure handling still runs, so a lost
    node's layers are still restored elsewhere.
  - It is shown in status with who set it and when.

### D. Live owner migration on the `Runner` path

A migration's states are:

    Planned → Reserving → Warming → CuttingOver → Verifying → Released
                               ↘ RolledBack ↙

The state is persisted with the load-source records, so an orchestrator
restart resumes or rolls back.

1. **Reserve.**
   - Admit the target for the import peak (#194).
   - Declare the queued peak so other loads see it.
   - If the target refuses, the migration stops there and nothing has
     changed.
2. **Cut A (non-blocking).**
   - The source takes an on-demand owner backup (`start_owner_backup`) without
     waiting for the 900 s cadence.
   - The owner streams its live state without pausing (D7), keeps stepping,
     and stays the only writer.
3. **Warm.**
   - The target loads cut A as a warm copy: redundant layers only, never
     stepped, never an owner.
   - It pays the import peak now, beside its other networks and under
     admission. No other network waits (non-blocking-load directive).
   - The target's decode and build time is measured, so the cutover pause can
     be predicted before the gate commits to it.
4. **Cutover.** One network only, at a step barrier.
   - **v1, pause and cut:**
     - The source pauses that network (`pause_for_handoff`) and streams the
       final cut.
     - The target drops its warm runner and installs the cut. Its memory peak
       is max(warm, import), the same as any load.
     - The pause is export + transfer + decode + build.
     - v1 is for networks that are not protected, and only when the predicted
       pause is at most `NM_PLACEMENT_MAX_PAUSE_MS`. That defaults to 60000
       (decision 3), and the pause is predicted from the measured warm
       import. A network over budget, BANC today, waits for M7 or M8.
   - **v2, delta cut (M8):**
     - The cut carries only state that changed since cut A:
       - per-neuron and per-synapse dynamic arrays;
       - plasticity traces;
       - neuromodulator state;
       - the step counter;
       - RNG state;
       - growth and pruning events since cut A's topology generation, as a
         topology delta.
     - It is applied in place to the warm runner, with no static decode and no
       import peak.
     - The target pause is at most 2 s for the shared brain. If the topology
       delta cannot be applied, the migration takes cut A again or rolls back.
   - **Term fencing, in both versions:**
     - The orchestrator raises the owner term of the moving layers.
     - The target is promoted with a placement-only `LoadNetwork` at term T+1.
     - The relay and ingress accept frames only from the current term's
       owner, and reject term T (INV-001, INV-014).
     - Inputs that arrive during the pause are buffered by the relay, up to a
       bound, and delivered to the new owner. Anything beyond the bound is
       rejected before admission and counted (INV-007).
5. **Verify.** The target must report:
   - the expected load fingerprint;
   - a step equal to the cut step;
   - steps advancing within `NM_HANDOFF_LAND_TIMEOUT_S`;
   - a digest of the cut equal to the one the source sent.
6. **Release.**
   - The source unloads, or it stays as the anti-affine warm copy (spec
     15.9) when the cost model wants one there. That saves a later warm load.
   - An owner backup from the new owner follows soon after, so the restore
     point follows the owner.

Rollback:

- **Before the cutover is committed:** the target unloads its warm copy, the
  source resumes (`Start`), and no term changes.
- **After the commit, before verification:** the source still holds the
  paused state, because it is not released until the target is verified. It
  is re-promoted at term T+2, and the target is unloaded.
- **Orchestrator restart:** the persisted migration record decides. Before
  the commit, roll back. After it, verify the target, or roll back to the
  source while the source still holds the state.

No worker process restarts: every step is a `LoadNetwork`, `Unload`,
`Start` or `StreamNetworkSnapshot` command. One migration runs per network,
and the global limit in C applies.

A **warm-copy move** (a new warm copy, then dropping the old) changes no
owner and needs no cutover. It is the first proactive action to go live
(M5).

**A bug to fix before reuse (M0b).** Autoscale's `migrate_network` stores
the final handoff state as the *held payload*. But with D7 restores on,
`plan_load` prefers the catalog's owner backup to the held payload. A target
with no record would therefore restore the latest owner backup instead,
which can be up to 900 s older, losing the learning since then. This is to be
confirmed by a test. The fix is to register the handoff cut as an owner
backup of the source (it is a consistent owner cut) rather than calling
`mark_network_replaced`, which would retire every earlier restore point.

### E. Sub-shards: what the engine supports today, and the plan

Audit (22 Dec):

- **The production unit is a whole layer, owned by one node.**
  - `layer_shard.rs`: a worker owns a contiguous range of whole layers.
  - `hierarchical_sharding.rs` plans 32-neuron sub-shard units (#64) but
    merges them per layer for the compatibility executor.
  - The proto's sub-shard messages are telemetry only.
- **Every worker imports the whole network.** A `LoadNetwork` payload is the
  full snapshot, and the runner then computes only its layer range. So layer
  sharding saves compute but not memory. BANC's problem is the whole
  network's import peak, not one layer's size.
- **`layer_range_for_active_layers` is min..max+1.** A non-contiguous owner
  set, for example [0, 2], would also make the worker compute layer 1, so
  layer 1 would have two writers. The compatibility planner did emit such
  sets (M0c found [0, 2]); M0c makes every owner set one contiguous range.
- **`neuron_shard.rs` (`NM_BODY_SHARDS`):** env-driven lock-step groups of
  neuron ranges, with a star topology and no failover. The orchestrator does
  not place them. Its storage partition is blocked by growth, morphology and
  plasticity (`partition_storage_blocker`).
- **Stable executor:** shard-owned state and fenced migration, but on a
  reference integer kernel only.

Plan:

- Real sub-shards need shard-local state and a partial import. Those are the
  Pi 5 plan's M3 (streaming shard load: each owner receives only its shard's
  state, and no process holds the whole network) and M4 (sub-layer shards
  with full biology through topology transactions). This plan does not build
  a second mechanism (D6).
- This plan's part (M9):
  - the cost model and gate treat a sub-shard as the placement unit;
  - a split is triggered when a unit's import peak or steady state fits no
    eligible node;
  - sub-shards migrate through the same protocol (D);
  - the simulator covers splits and merges.
- Until then: a load that fits no node is refused with an alert that states
  the split it would need. It never falls back onto a protected node, which
  #194 already ensures.

### F. Import peak

- **The discrepancy.** The audit's model, using BANC v888 counts (188,508
  cells, 13.64 M synapses), gives about 5-9 GB. #194 modelled 46,095 MB, and
  cpu-e measured about 53 GB.
- **A hypothesis, unverified.** A dense matrix, for example `w_out` at
  727 × 188,508 = 137 M cells, may be charged per cell at the 336 B
  morphology-synapse rate, or the production checkpoint really holds dense
  morphology.
- **Why the local data cannot settle it.** The only local BANC file
  (`network_drosophila_banc.json`, 692 MB, dense 10 × 2000) is not the
  production checkpoint.
- **M7.1, measure (read-only, run by the coordinator).**
  - `examples/mem_audit.rs` does a full import, about 53 GB for BANC, so it
    cannot run anywhere safe today.
  - First, add a streaming `--counts-only` mode to `examples/mem_audit.rs`
    that holds nothing. It reads the snapshot from a path or `-` (stdin) and
    prints:
    - the per-section counts;
    - the dense dimensions;
    - the morphology synapse count;
    - what `estimate_runner_memory` would charge for each section.
  - The coordinator then runs
    `ssh cpu-b cat <checkpoint> | mem_audit --counts-only -` on the laptop,
    under a small `MemoryMax`, through cool-run.
  - The section that the 46 GB charge comes from is the one to explain. The
    `w_out` × 336 B hypothesis is the first thing to test.
  - **Found in the code (22 Dec), before any measurement:** the morphology
    build routes one synapse per non-zero weight (a dense row skips its
    zeros). The estimate charges the morphology for every cell, though, in
    two cases:
    - a matrix that loads dense inside a network that loads sparse
      (`estimate_morphology_synapses`: rows × cols);
    - a matrix that loads sparse from dense `data`
      (`SnapshotMatrixMetadata::sparse_entries`: rows × cols, because the
      metadata decoder does not count non-zero values). This also inflates
      its sparse rows, ledger and running terms.

    On a synthetic fixture (CSR recurrent layers beside dense projections),
    `--counts-only` shows 475 synapses charged against 148 present; the
    stored morphology has 148. Whether this is BANC's 46 GB depends on how
    its `w_in`, `w_out` and between-layer matrices are stored, which the
    measurement shows.
  - **Proposed correction, a separate PR after the measurement:** the
    metadata decoder counts the non-zero values of dense `data`, and the
    estimate charges those. A failing fixture test comes first. Admission
    does not change in the `--counts-only` PR. The corrected model must
    still cover the 53 GB measured on cpu-e, unless the measurement explains
    that peak by something else: an under-estimate is the dangerous
    direction (the 20 Dec out-of-memory cascade).
  - Read the worker's `memory.peak` around one import.
  - Reconcile model and measurement to within ±15 %. The admission model is
    corrected in both directions, because an over-estimate keeps BANC off
    nodes that could hold it.
- **M7.2, cut the peak.** Each change must be bit-identical on the load
  parity tests:
  - a lean route-map build, with u32 triplets and in-place deduplication
    (about 10-12 %);
  - an in-place morphology restore with exact capacity (about 10-12 %);
  - connection presence built from the decode;
  - the CSR decoded straight into `SparseRows`, so the CSR and the rows never
    coexist;
  - `runtime_state` and the presence CSR dropped as soon as the morphology
    restore no longer needs them;
  - decoding from a reader or spool without holding the payload (about 3 %);
  - a single-pass `from_slice` decode for speed (the #192 follow-up).
- **M7.3, bound the transient.** The Pi 5 plan's M3 chunked checkpoints bound
  the transient to +10 % of the shard.

### G. Estate-wide and GPU-aware

- **Node class.**
  - Declared by the worker through `NM_NODE_CLASS`. The default comes from the
    hostname prefix: cpu, gpu, llm, pi, ctl.
  - Reported in the heartbeat.
  - Used only as the C_class bias and for eligibility.
- **GPU.**
  - Detected natively on the worker (`nm-gpu`, OpenCL device enumeration,
    `/dev/nvidia*`, `/dev/dri`), without Tracey.
  - Reported with device memory.
  - Preferred only for kernels with a validated GPU path.
- **Small nodes.** pi-x (CM5, 8-16 GB) and ctl-host are eligible for units whose
  import peak fits them. llm-host serves the 27B LLM, so it carries a low class
  bias and its measured contention.
- **The control plane itself is pinned.** These are the coordinator's
  findings from a read-only look at k3s on 22 Dec.
  - **Storage is not what ties it to cpu-f.** The orchestrator's data volume
    (the owner backups) and the web UI's data use the PVC
    `aarnn-web-ui-data`. Its storage class is `continuum-shared`, the NFS
    subdir provisioner that cpu-b serves. Any node that can mount it already
    reaches the backups.
  - **The network address is.**
    - The orchestrator runs with `hostNetwork=true` and advertises cpu-f's LAN
      address (`continuum_tenant_aarnn_orchestrator_advertise_host`).
    - The native workers, which run outside the k3s overlay (cpu-a, cpu-c to cpu-e,
      gpu-a, gpu-b), connect to that address.
    - Gail's mirror input enters there.
  - **The other two selectors have no storage reason.** The web UI and
    control API are plain hostname pins to cpu-f.
  - **The engine DaemonSet is held on cpu-b** because its image is the
    64K-page HWE variant. That should become a capability requirement, a
    page-size node label, rather than a hostname pin.
  - **The k3s nodes today** are pi-1, pi-3, pi-4, cpu-b, cpu-f and
    deploy-host, all arm64.
  - **Relocation therefore needs two things before the hostname selector can
    go:** a stable floating address, and adopt-on-start.
    - The floating address is either a LAN VIP that follows the orchestrator
      pod, or worker-side discovery of the current orchestrator. Workers and
      the Gail gateway must reach the orchestrator wherever it runs.
    - Adopt-on-start: an orchestrator that starts beside running workers
      *adopts* their placement (`AdoptLiveState`). It issues no reloads and no
      moves during the minimum residence, so the 20 Dec "re-place everything,
      then OOM cascade" cannot recur.
  - The deploy side is the coordinator's work: the address, the selectors,
    and the page-size label. The code side is in M10.

### H. Decision reporting (agentic and non-blocking)

- **The record.** A `PlacementDecision` holds:
  - id, time, network, units, from, to;
  - the action: `stay`, `move`, `warm-move`, `refuse`, `rollback`, `freeze`;
  - cost terms before and after, the benefit and the threshold;
  - the gate's verdict and reason;
  - the policy version and a snapshot of the smoothed inputs;
  - for a move, the migration state.
- **Logged once per change.** Logs are deduplicated by signature, as
  `warm_copy_verdicts` already does. M0 is the first instance.
- **Where it is exposed.**
  - `GetSystemStatus`, as an additive proto field.
  - The web UI's `/api/status`.
  - `/metrics`: moves, rollbacks, refusals, frozen state, and the pause
    histogram.
- **MCP tools** in the web UI gateway, the only HTTP surface:
  - `placement_status` and `placement_explain(network)`, at observe level;
  - `placement_freeze`, `placement_unfreeze` and
    `placement_propose(network, target)`, at control level. A proposal goes
    through the same gate.
  - Authorisation uses the shared `service_access` contract
    (`aarnn:observe`, `aarnn:control`).
- **Plain English.** Explanations read like: "BANC stays on cpu-e: no other
  node can hold its 46 GB import peak; layer 0 is 8 % slower beside it; it
  moves when gpu-a or cpu-a has room."
- **Non-blocking.** The policy is pure and runs on a snapshot taken off the
  cluster lock. A pass is bounded (O(units × nodes)) and never blocks a
  heartbeat.

## Milestones

**M0 — Log spam and correctness hygiene (small PRs, no behaviour flag).**

- **M0a, in review.** `plan_backed_node_load` announced and recorded a load
  on every placement pass, even when the caller then held it back. A load is
  held back when the node refused it and still lacks room, or when the same
  load is already queued.
  - Effects: about 40 "load layers ... [restore]" lines a minute; a
    load-source record rewritten (with a fresh issue time) and persisted on
    every pass; and a held-back copy refresh holding the network's single
    copy-refresh slot.
  - Fix: the planned load (`PlannedBackedLoad`) changes nothing until it is
    sent. Sending it announces and records it, and charges the slot. A load
    that is already queued is recorded as before, but not announced again.
  - Test: `central_backup_tests::a_planned_load_changes_nothing_until_it_is_sent`.
  - Rollback: revert. There is no persisted-format change.
- **M0b. The autoscale handoff with D7 on** (D, above). PR #197.
  - Failing test first: the moved network landed at step 40, the last owner
    backup, rather than 65, the state cut for the handoff.
  - Fix: `publish_handoff_state` writes the held cut as an owner backup of
    the source's layers (`record_handoff_backup`) before it publishes the
    handoff, so `plan_load`'s preferred restore point is the cut. A failed
    write refuses the handoff. When the handoff is abandoned because the
    payload changed under it, the new restore point is invalidated.
  - Tests: `a_migration_handoff_lands_the_final_state_not_an_older_backup`
    (failed before the fix) and
    `an_abandoned_handoff_leaves_no_restore_point_behind`.
  - Rollback: revert. A restore point it wrote is an ordinary owner backup.
- **M0c. Every node owns one contiguous range of layers.**
  - **Finding:** a sweep over the compatibility planner (9 layer layouts, 6
    host sets, every home) failed at once. With layers [40, 400, 40] on hosts
    of capacity [10, 1], the home host was given [0, 2], so it also computed
    layer 1, which the other host owned.
  - **Cause:** the "retain a second executable owner" step moved the
    heaviest layer off the home host, and the heaviest layer can be a middle
    one. Latency-first coalescing, which picks each layer's host on its own,
    can split a range in the same way, and so can a layer pin or a kept
    (sticky) placement.
  - **Fix:**
    - the retain step moves only the first or the last layer;
    - `contiguous_layer_owners` regroups the planner's per-layer owners before
      backups are chosen. Walking the layers in order, each owner keeps its
      first run, and a layer whose owner's run has already ended goes to the
      owner of the run in progress;
    - `make_active_ranges_contiguous` applies the same walk to the final
      assignment, after the layer pins, whatever produced it. A moved layer
      leaves its old owner as a warm copy. An `[alert]` names the moves and
      is logged when they change, not on every pass;
    - a worker that is handed a split set logs an `[alert]` naming the
      layers it would also compute.
  - **Why the worker alerts rather than refuses:** the orchestrator re-sends
    a refused `LoadNetwork` on its next pass, so a refusal would loop and
    leave the network unowned. The orchestrator now never sends a split set;
    the worker alert catches an older or foreign orchestrator.
  - **Tests:**
    - `the_compatibility_planner_gives_every_node_one_contiguous_range`
      (failed before the fix);
    - `split_owners_are_regrouped_into_one_range_each`;
    - `a_pin_that_splits_a_range_is_regrouped_and_keeps_its_warm_copies`;
    - `central_backup_tests::placement_never_hands_a_node_a_split_range`
      (a pin splits [0, 1, 2]: regrouped, logged once, stable).
  - **Rollout note:** if a live network has a split owner set when this is
    deployed, the first pass moves the stray layers once, with the alert.
    Checked on 22 Dec (read-only, the orchestrator log over 90 minutes): none
    has one, so the rollout moves nothing. The shared SNN is [0] on cpu-e and
    [1, 2] on cpu-a; BANC is [0] on cpu-e; tenant-aarnn and nao_0 are on the
    cpu-b engine; the warm sets are contiguous.
  - **Rollback:** revert. Nothing is persisted.
- **M0d. Owner restores take import priority over warm copies on a node.**
  - **Evidence, 22 Dec** (coordinator):
    - After cpu-e's upgrade, the import for the shared brain's layer 0 owner
      ran from 16:18:55 to 17:10:55, which is 52 minutes.
    - A tenant-aarnn warm-copy import ran on the same node at the same time.
      The two imports shared the `nm-import` threads, with 37 cores busy.
    - BANC's owner load waited 3,050 s for the budget behind them.
  - **Wanted:**
    - Import classes in `node_loads`, in this order:
      1. owner restores of a protected network;
      2. other owner restores;
      3. warm copies.
    - A warm-copy import starts only when no owner restore is queued or
      running on that node.
    - Better still, warm copies get a lower share of the import threads.
    - A running import is never paused or aborted for this. Only the queue
      order and the thread share change.
  - **Approach:**
    - Admission gains a class taken from the load: protected owner, owner,
      or warm copy (`load_makes_owner` and the protected set).
    - Waiting loads are admitted by class, then in arrival order.
    - A warm copy waits while an owner restore is queued or running on the
      node.
    - Import parallelism is split by class. Warm copies are capped at a
      fraction of the import pool, for example a quarter, while an owner
      restore runs.
    - The orchestrator issues the owner restore first when it plans both in
      one pass. This part is not in the node-side PR; it follows with M1,
      because the node now orders what it is given whatever the issue order.
  - **Tests:**
    - `an_owner_restore_queued_after_a_warm_copy_starts_first`;
    - `a_protected_owner_restore_goes_before_other_owner_restores`;
    - `a_running_warm_import_is_never_paused_or_aborted`;
    - `a_warm_import_beside_an_owner_restore_gets_a_quarter_of_the_threads`
      (replaces the planned "owner restore finishes first" test: finishing
      order depends on sizes, the thread share does not);
    - `a_load_is_classed_as_a_protected_owner_another_owner_or_a_warm_copy`.
  - **Rollback:** revert. Nothing is persisted.

**M1 — Decisions, deprecations and freeze (observe only).**

- The `PlacementDecision` type and its log deduplication.
- Status fields in `GetSystemStatus` and `/api/status`, and the `/metrics`
  counters.
- Layer pins and `NM_AUTOSCALE_PINNED_NETWORKS` still work, but are logged once
  at start and on every change as "deprecated: placement is automatic", and
  shown as such in status.
- `NM_PLACEMENT_FREEZE` is parsed and reported.
- Today's reactive decisions (refusals, warm-copy verdicts, the N5 verdicts,
  pin refusals) are emitted as `PlacementDecision` records.
- Demonstration: unit tests for record and deduplication, and status-JSON
  golden tests.
- Safe because nothing moves.

**M2 — Signals.** Additive proto fields; an old worker reports 0, which
means "unknown". Each added signal:

- per-network steps/min and the compute EWMA (from step_watch), per node;
- spike bytes per layer per second;
- a peer RTT probe: a small ping every 30 s over the existing channels, with
  EWMA and p95;
- per-network ingress frames per second;
- node class;
- native GPU inventory;
- a `capabilities` bitset, so a worker can say it supports term-fenced
  promotion and the delta cut;
- Gail demand: the orchestrator *polls* the gateway with a read-only
  `GET /internal/llm-mirror/activity` every 30 s, using a service token. A
  timeout or error means "unknown", and the protected weight floor then
  applies (decision 4);
- web UI session counts.

Demonstration: heartbeat round-trip tests with mixed-version fixtures (an
old worker with the new orchestrator, and the reverse).

**M3 — The estate simulator and the cost model (pure, test-only effect).**

- `src/placement_policy.rs`:
  - a pure `evaluate(&EstateView, &PolicyState, now) -> Vec<PlacementDecision>`;
  - a `WorkloadPredictor` baseline: EWMA mean and variance per (network,
    node), with a node-class fallback;
  - the gate from C.
- `src/placement_sim.rs` (tests and an example binary):
  - a deterministic fake clock;
  - fixtures modelled on the estate: cpu-a to cpu-f, gpu-a and gpu-b, llm-host, pi-x
    and ctl-host, with today's caps;
  - networks: the shared brain (per layer), BANC (a 46 GB import peak and a
    few GB steady), tenant-aarnn, the fleet networks and a Pi-sized network;
  - demand traces: Gail bursts, NAO frames;
  - fault schedules: a node lost or joining, memory pressure, a growth burst,
    a migration failing at each state.
- Properties checked over many seeds:
  - **no flapping:** at most k moves per unit per simulated 24 h, and no
    return to the old node within residence;
  - **no OOM:** on every node at every tick, the steady state plus the
    in-flight import peaks stay within the budget;
  - **Gail never degraded:** a protected network's predicted step time and
    I/O RTT are never worse than its baseline + ε because another network
    moved;
  - **work-conserving:** an idle eligible node gets work whenever the
    benefit clears the threshold;
  - **convergence:** static inputs reach a fixed point within N passes;
  - **determinism:** the same seed gives the same decision digest.
- Named scenarios:
  - `banc_stays_beside_l0_until_a_node_can_hold_its_import_peak`;
  - `banc_leaves_l0_when_gpu_a_gains_room`;
  - `a_node_join_draws_work_without_moving_protected_owners`;
  - `noisy_step_times_do_not_flap`;
  - `a_failed_migration_backs_off`.
- Demonstration: `cargo test --lib placement_policy:: placement_sim::`.

**M4 — Shadow mode in production.**

- `NM_PLACEMENT_PROACTIVE=shadow` runs `evaluate` every 60 s in the
  orchestrator and records "would move" decisions. It acts on nothing.
- Gate to M5: the coordinator reviews at least 48 h of shadow decisions. The
  decision rate must be within the simulator's bounds, there must be no
  shadow flapping, and every proposed move must be explicable.

**M5 — Proactive warm-copy moves.**

- Warm copies are relocated by cost: load the new copy, then drop the old.
  No owner changes.
- The deploy-side layer pins were already removed on 22 Dec at 17:22Z (swarmhpc #452).
- Demonstration: orchestrator tests with workers in-process, and in
  production, warm-move decisions with step rates unchanged.

**M6 — Live owner migration v1, for networks that are not protected.**

- The protocol in D with pause and cut:
  - the owner term on `LoadNetwork` and on relay frames;
  - the persisted migration record;
  - rollback.
- Order of use: the fleet networks first, then BANC.
- Tests, in-process workers and deterministic fault points:
  - `a_live_owner_move_keeps_one_owner_and_loses_no_steps` (IT-DIST-007
    analogue);
  - `a_target_failure_before_cutover_leaves_the_source_running` (CT-009);
  - `a_source_failure_after_cutover_commit_resumes_on_the_target` (CT-010);
  - `an_orchestrator_restart_mid_migration_resumes_or_rolls_back`;
  - `a_stale_term_frame_is_rejected`;
  - `inputs_during_the_cut_are_buffered_or_counted`;
  - `no_other_network_pauses_during_a_move`.
- Long suites run on gpu-b through fly-run.

**M7 — Import-peak reconciliation and reduction.**

- Can run in parallel from M0. The steps are F's M7.1 to M7.3.
- Acceptance:
  - the model is within ±15 % of the measured peak;
  - BANC's peak falls by a measured fraction, with the target set after
    M7.1 (Decision Log);
  - loads stay bit-identical.

**M8 — Delta cut (v2), and moves for protected networks.**

- The runner exports and applies a "dynamic section", plus the topology delta.
- Pause at most 2 s for the shared brain.
- Gail is measured before and after: mirror accepted/rejected and latency.
- Only then are protected networks movable, and only inside Gail-quiet
  windows.

**M9 — Sub-shard placement.** After the Pi 5 plan's M3/M4: the placement
unit becomes the sub-shard, with split and merge triggers, migration through
D, and simulator coverage.

**M10 — Estate-wide coverage and a relocatable control plane.**

- Small nodes join the eligible set.
- **Prerequisite: a stable floating orchestrator address.** Either a LAN VIP
  that follows the orchestrator pod (deploy side), or worker-side discovery
  of the current orchestrator (code side).
  - If discovery: workers and the Gail gateway re-resolve the orchestrator
    when a connection fails, and accept only an authenticated control-plane
    identity (spec 15.7).
  - Test: `a_worker_follows_a_relocated_orchestrator`.
  - Until this exists, the orchestrator stays where it advertises its address.
- Adopt-on-start. Test:
  `an_orchestrator_start_beside_running_workers_issues_no_loads`.
- The engine DaemonSet's hostname pin becomes a page-size capability label.
  That is deploy-side, and the coordinator's work.
- The coordinator does the deploy-side control-plane relocation: the
  address, then the removal of the hostname selectors.

**M11 — Pins removed.** After the rollback window, which ends with M6 stable
for 14 days, `LayerPins` and `NM_AUTOSCALE_PINNED_NETWORKS` are removed. The
freeze switch remains.

## Progress

- [x] `2026-12-22 15:30Z` Audits done:
  - signals and status surfaces;
  - sub-shard support;
  - owner-move mechanics;
  - the import-peak model.

  Findings are in the orientation table and sections B-F. Evidence: code
  reads on origin/main 932348fe.
- [~] `2026-12-22 16:35Z` M0a (log spam). Branch `fix/backed-load-log-spam`,
  commit 38f1689d. It is a draft PR awaiting CI and the coordinator's review.
  - `cargo check --locked --all-features --lib --bins --tests`: rc 0, with no
    warnings in the changed lines.
  - `central_backup node_loads:: node_sharing:: placement
    distributed::tests::a_refused`: 152 passed.
  - `distributed:: snapshot_payload_tests migration_log_tests placement
    autoscale`: 382 passed and 1 failed. The failure was
    `nonblocking_tests::a_long_import_never_slows_the_networks_already_stepping`.
    The network "stood still for 2104 ms" on two attempts, which matches
    cool-run's 2 s thermal freezes of the build slice (logged at the same
    time). Run on its own twice, with no freezes, `nonblocking_tests::`
    passed both times: 18 passed, 0 failed, 1 ignored.
- [x] `2026-12-22 17:30Z` Coordinator review: the plan is approved, with
  decisions D8-D13 and the amendments above. #195's code is approved. It
  stays draft until its CI is green and release run 51076923522 has finished,
  because main is frozen. The coordinator marks it ready and merges it.
- [x] `2026-12-22 18:35Z` M0b (autoscale handoff with D7 on). Draft PR #197,
  branch `fix/autoscale-handoff-d7`, commit 19a5bcb8.
  - The failing test came first: landed at step 40, not 65.
  - `central_backup autoscale handoff migrat`: 140 passed.
  - `distributed:: autoscale snapshot_payload_tests`: 364 passed, 0 failed,
    1 ignored.
  - `cargo check --locked --all-features --lib --bins --tests`: rc 0, with no
    warnings in the changed lines.
- [x] `2026-12-22 19:00Z` M0c (one contiguous range per node). Draft PR
  #198, branch `fix/contiguous-layer-owners`, commit 5a914c36.
  - The sweep test failed first: [40, 400, 40] on [10, 1] gave the home host
    [0, 2].
  - `distributed:: hierarchical`: 341 passed, 0 failed, 1 ignored.
  - `contiguous split placement_never pin planner`: 41 passed.
  - `cargo check --locked --all-features --lib --bins --tests`: rc 0, with no
    warnings in the changed lines.
- [x] `2026-12-22 19:30Z` `mem_audit --counts-only` (M7.1 tool), done
  before M0d at the coordinator's request. Draft PR #199, branch
  `feat/mem-audit-counts-only`, commit 53f90db6.
  - `estimate_runner_memory` is now `estimate_runner_memory_breakdown(..)
    .estimate()`. On six fixtures, the breakdown gave the same numbers as the
    previous code (checked by a temporary copy of it, then removed), and its
    items sum exactly to the totals
    (`the_memory_breakdown_sums_exactly_to_the_estimate`).
  - `estimate breakdown morpholog snapshot_metadata`: 93 passed.
  - Smoke runs from a path and from stdin give the same counts; the audit
    holds under 4 MiB of heap.
- [x] `2026-12-22 20:25Z` M0d (owner restores before warm copies on a
  node). Draft PR #200, branch `fix/owner-restores-first`, commit 61810f01.
  - The four `node_loads` tests came first, against a stub: 20 passed and
    4 failed. An owner restore beside a warm import got 1 thread, not 8; a
    warm import beside an owner restore got 4 threads, not 2; the warm copy
    did not wait; the protected restore timed out.
  - `node_loads::`: 24 passed.
  - `node_loads node_sharing distributed:: central_backup`: 411 passed,
    0 failed, 1 ignored.
  - `cargo check --locked --all-features --lib --bins --tests` and the
    default-feature check: rc 0, with no warnings in the changed lines.
- [x] `2026-12-22 21:55Z` Review fixes, after an independent read-only
  review of #197, #198 and #200. Each finding was checked in the code
  first; each branch got one push.
  - #197 (`1a81c7cb`):
    - An owner backup that an operator replacement overtook during its
      transfer is no longer recorded. This covers scheduled backups too.
    - An abandoned handoff invalidates its backup and drops the loads
      queued from it.
    - `record_handoff_backup` applies `next_owner_backup`'s guards: the
      owner must run the load issued to it, and on its authoritative
      layers. Otherwise it refuses the migration.
    - Three new tests failed first. `distributed:: central_backup
      autoscale`: 391 passed, 0 failed, 1 ignored.
  - #198 (`d459ca04`):
    - The regroup moves the fewest layers. It is an exact search over
      contiguous owner orders, and it prefers a receiver that holds a warm
      copy.
    - In the rebalance guard, a regroup that needs a move losing learned
      state is refused as a whole and alerted. The split is left for a
      handoff (M2) or an operator (D17).
    - `distributed:: central_backup hierarchical`: 380 passed, 0 failed,
      1 ignored.
  - #200 (`75eff9cb`):
    - An owner `LoadNetwork` stops a still-waiting warm load of the same
      network and takes its place on the next heartbeat.
    - A warm wait over 600 s raises one alert.
    - An owner import counts warm imports' threads up to a quarter of the
      share, so threads held stay under 1.75 times the share.
    - The protected-set agreement between worker and orchestrator is
      documented.
    - `node_loads node_sharing distributed:: central_backup`: 412 passed,
      0 failed, 1 ignored.
- [x] `2026-12-22 20:38Z` M7.1 measured by the coordinator:
  `--counts-only` on BANC's production checkpoint (2.03 GB, 385 s,
  13.5 MiB heap). 39.4 GiB of the 45.6 GiB modelled import peak was the
  runner built from the configuration before the import (see Surprises).
- [x] `2026-12-22 22:10Z` M7.2a (every snapshot load imports into an
  import shell). Draft PR #201, branch `fix/import-shell-dense`, commit
  `f3f0786f`, stacked on #199.
  - BANC's modelled import peak drops from 45.61 GiB to 6.17 GiB. Its
    admission charge becomes the 15.16 GiB payload floor.
  - Parity: a shell import gives the configured runner's snapshot, after
    the import and after 40 steps, for four fixtures. Both tests failed
    first.
  - `shell import estimate breakdown sparse_tests snapshot_metadata`: 115
    passed. `distributed:: node_preload central_backup`: 381 passed,
    0 failed, 3 ignored.
- [x] `2026-12-22 22:30Z` M7.2b (a nearly empty matrix loads sparse by its
  density). Draft PR #202, branch `fix/sparse-by-density`, commit
  `5177c79c`, stacked on M7.2a.
  - The rule: under 5 % non-zero, at least 64 MiB dense (D16).
  - Stepping parity holds with growth, removal and plasticity. All four
    tests failed against a stub.
- [x] `2026-12-22 23:05Z` Present-synapse correction (D14). Draft PR #203,
  branch `fix/morph-estimate-present-synapses`, commit `60d0bc0b`, stacked
  on M7.2b.
  - The decoder counts the non-zero values of dense `data`. Sparse rows
    and morphology are charged by present synapses.
  - d382dc5b's test failed first (415 charged, 211 routed).
  - A value that is not a number counts as a synapse and is skipped, so a
    broken checkpoint's metadata still decodes and its full decode still
    refuses it.
  - Present-synapse tests: 129 passed. `distributed:: node_preload
    central_backup placement held_network checkpoint`: 410 passed, 0
    failed, 3 ignored.
- [x] `2026-12-23 00:45Z` Review of the #199-#203 stack (coordinator's
  independent review). #199 and #203 are to merge. #201 and #202 were not
  safe to deploy as they stood. Fixes are on the stack, pushed once:
  #201 `d80183e5`, #202 `b7c34e1a`, #203 `02b7fbb7` (rebased).
  - **Mixed-version under-charge (blocking):**
    - Workers now advertise their load path in
      `HeartbeatRequest.load_memory_model`: bit 1 is the import shell and
      bit 2 the density rule. Older workers send 0.
    - At delivery, the orchestrator declares the current estimate only to
      a worker that has every bit, and the legacy estimate (the costliest
      path) to the rest.
    - Every delivery also carries `legacy_load_memory_bytes` and the model
      it was estimated for. A worker never trusts a peak estimated for a
      path it lacks: it then takes at least the legacy one.
    - Backup entries record the legacy peak too.
    - Test: `an_old_worker_is_declared_the_legacy_load_peak`. Against a
      delivery that ignores the model, the old worker got 67.5 MB, not
      579.5 MB.
  - **Reset and the preload fallback (should-fix):**
    - A Reset now admits `Runner::new(initial_config)` into the node's load
      budget before building it, without waiting
      (`LoadBudget::try_acquire_now`). It is refused, with the sizes, when
      it does not fit; nothing changes.
    - The preload's fallback builds (a failed dense import, or a snapshot
      that does not decode) are admitted the same way, else the node keeps
      the import shell.
    - Rebuilding from the initial snapshot was rejected (D18).
  - **The import shell's sparse branch (nit):** not changed; its doc is
    corrected instead (D19).
  - **Metadata decode under the cluster lock (#203 nit):** verified that
    none decodes a large checkpoint.
    - Every decode under the lock is capped at `SMALL_HELD_PAYLOAD_BYTES`
      (1 MiB) or reads `NetworkStatus.config_json`, which every writer keeps
      to a configuration.
    - Large payloads are prepared off the lock (`prepare_off_lock`,
      `spawn_blocking`).
    - The node preload's metadata decode holds no lock or budget mutex.
    - No change. A latent risk is recorded under Surprises.
- [x] `2026-12-23 02:45Z` Second independent review of the stack at
  `02b7fbb7`. Every finding was checked against the code first, and all
  were valid. Fixed on #203's branch, local until the release completes:
  `56e416a6` (fixes), `e398f2b8` (allocation test) and `5cb89a7e` (the
  text phase).
  - **Rollback safety (blocking):** a backup entry's `load_memory_bytes`
    is now the legacy-path peak, forever, because every older reader
    takes it as safe for any worker.
    - The current estimate is stored beside it, in
      `current_load_memory_bytes` and `load_memory_model`.
    - It is declared only when the entry's model is exactly this build's
      CURRENT.
  - **Per-node models in placement:** the heartbeat's load-memory model is
    stored per node. Room checks, the warm-copy room, the promised-memory
    ledger and the queued-load ledger now charge each node what it would
    be declared. A node with no heartbeat yet is charged the legacy peak.
  - **Reset refusals:** the orchestrator admits its own shard's Reset
    before it sends any node the command.
    - A worker that refuses one reports it in its heartbeat
      (`Resources.control_refusals`).
    - The orchestrator then stops the network on every node, once per
      refusal, with an `[alert]`.
    - `command_results` was not reused: its validation refuses every
      command type but stable activation.
  - **Config-only loads:** a `LoadNetwork` of a bare configuration is
    charged its configured build (`estimate_configured_runner_bytes`), on
    the worker and in placement.
    - A reload is not charged it, because it applies the configuration in
      place.
    - An older worker still runs such a load unbudgeted (pre-existing).
  - **The per-path peak:** a worker is charged the largest of its paths'
    peaks, each on its own path's estimate (`worker_load_peak_for`).
    - The old `load_peak_with_text` fell as `steady` rose below the
      payload, so the componentwise largest estimate could fall below a
      path's peak. Since `5cb89a7e` the peak rises with every figure.
    - The mixed estimate is now test-only.
  - **Dense presence:** every presence matrix given as dense `data` is
    charged decoded dense, also when its weights load sparse by their
    density.
  - **Unknown model bits (nit 8):** with no legacy figure, the worker
    falls back to the payload multiple.
  - **`try_acquire_now` (nit 9):** it keeps the room of a starved waiting
    load, and, with nothing running, that of the oldest waiting load.
  - **Tests (nit 7):**
    - an older catalog entry is parsed and read as legacy;
    - the racy assertion on the process-wide budget is removed;
    - a counting-allocator integration test measures the estimates
      against the heap really allocated
      (`tests/load_memory_allocation.rs`).
  - **Measured** (an AARNN network of 2 layers of 400 cells, growth on, no
    morphology):
    - the load peaks at 85.6 MB, while the 53 MB text and its decoded copy
      are both held;
    - modelled: 83.3 MB, 2.7 % short, because `load_peak_with_text`
      counts the text in place of the steady heap. That is within the
      15 % acceptance band;
    - declared: 425 MB (the payload floor);
    - the modelled steady heap, 75.8 MB, is mostly the 64 MiB runner base
      (27.7 MB measured);
    - `Runner::new`: 27.5 MB held, against 78.3 MB estimated.
  - Results: runner suites 228 passed. `distributed:: node_preload
    central_backup node_loads load_payload placement held_network
    checkpoint`: 445 passed and 1 failed. The failure was the timing test
    `a_slow_peer_saturates_only_its_own_queue`, while cool-run was
    freezing the build at 99-100 °C. It passed alone on the rerun.
    Allocation test: 1 passed. Integration tests: 6 passed. Checks:
    all-features and default are clean, with no warning on a changed line.
  - **The text phase, modelled on its own (`5cb89a7e`, the coordinator's
    request):** `load_peak_with_text` is now the larger of two moments:
    the text beside the whole decoded snapshot and the runner the import
    fills, or the import.
    - The metadata pass counts what the full decode gives the sections it
      skips, as it skips them (`DecodedFootprint`). This entry called it an
      upper bound; the third review showed it is not one (below).
    - This covers the stored morphology (`decoded_morph_bytes`) and the
      rest (`decoded_rest_bytes`): runtime state, topology, procedural
      reconstruction, skull membrane, gap-junction lists and connectome
      labels.
    - The allocation test now requires the model alone, without the
      floor, to cover the measured peak: 85.6 MB measured, 117.3 MB
      modelled (37 % over; the 15 % band is reported as a soft check).
    - Still charged only through the per-cell term: what the import builds
      from a dense load's stored morphology. The floor covers that until
      the model charges it, and only then can the floor be lowered.
    - Results: allocation 1 passed, runner suites 230 passed, distributed
      suites 446 passed, checks clean (all at two test threads).
- [x] `2026-12-23` Third review of the stack (`02b7fbb7..5cb89a7e`):
  nothing blocking; findings 1, 2, 3, 5, 6, 8 and 9 fixed, 4 and 7
  partial. Each item below was checked against the code first, and each
  was valid. Fixed locally (`S1-S4` and the nits), with SHAs and results
  under the next entry.
  - **S1, a replayed refusal could stop a healthy network.** A worker
    reported a refused Reset for 15 minutes, and nothing cleared it when a
    later Reset or Start succeeded. The orchestrator kept its record of
    refusals acted on in memory only. So an orchestrator restart or
    failover within the window, after the operator had made room, reset
    and restarted the network, stopped it again. Now:
    - every control the orchestrator issues to every node of a network
      (the operator's Start, Stop, Reset or Repeat, and its own Stop for a
      refusal) carries `NetworkCommand.control_issued_at_ms`, strictly
      increasing per network. A node-local pause or resume (a migration)
      carries 0;
    - a worker echoes the refused command's stamp in
      `ControlRefusal.command_issued_at_ms`, and stops reporting the
      refusal once a Start, Reset or Repeat issued after it succeeds there,
      or the network is unloaded. A Stop leaves it reported: the network is
      stopped either way;
    - the orchestrator ignores a refusal of a command issued before its own
      last control of that network. This covers a refusal still in flight
      when the operator controls the network again.

    Round 3 found this let a later Start or Repeat supersede a refused
    Reset, and replaced it: see the fourth review below.
  - **S2, a bare configuration to an older worker.** It was delivered with
    `load_memory_bytes` 0, so a #194 worker built it unbudgeted (BANC's
    configuration: 39.4 GiB). The queued load now keeps the configured
    build (`estimate_configured_runner_bytes`). It is declared, on both the
    current and the legacy figure, to every worker that does not report
    running the network. A worker that runs it applies the configuration to
    its copy, and is not charged the build.
  - **S3, the allocation test proved little.** The 64 MiB base term alone
    covered a fixture that allocates tens of MB. Under default features no
    snapshot carried a morphology. Under `--all-features` the "morphology
    on" case stored almost none: AARNN zeroes the weights of a network
    that routes through its morphology, and grows them. The test now:
    - measures a minimal network (one cell a layer) and requires the model
      to cover it with the base term;
    - requires the model without the base term to cover what the network
      allocates beyond the minimal one;
    - under `morpho` and `growth3d` (CI's Verify X64 job runs every
      integration test with `--all-features`), requires the snapshot to
      store at least 8 MiB of morphology routed on its weights, and loads
      it also as a network that routes through it (`use_morphology`);
    - requires the network's load to allocate at least 4 MiB more than the
      minimal one's.
  - **S4, the census is not an upper bound.** It sees JSON, not the types
    it decodes into. Fixed where JSON shows it:
    - a `null` is charged 24 bytes (an absent `Option` of a vector or a
      string; it was 8);
    - elements some of which are `null` are charged a tag each;
    - an object outside any collection is charged the larger of a struct
      and a map (a string-keyed map of 64 or fewer entries was charged as
      a struct, with no table or key bytes).

    The elements of a collection are not taken for maps when their key
    sets differ. That rule was tried and dropped: the morphology's structs
    leave out fields that hold their defaults (`skip_serializing_if`, as
    `Synapse.bent` and `AxonSeg.myelin`), so their keys differ, and the
    rule made the decoded morphology 2.3 times what the decode holds.

    A margin of 8 bytes an element covers structs in collections. Still
    not seen, and covered only by the margin and by the many fields that
    take less than the 8 bytes charged (the `f32`, `u32` and `bool` fields
    of the morphology's segments):
    - fields absent from the JSON;
    - a present `Option<f64>` or `Option<u64>` struct field;
    - an absent `Option` of a struct larger than 24 bytes;
    - padding;
    - a collection of maps with 64 or fewer keys.

    The docs no longer call it an upper bound.
  - **Nits:** the per-node load models of evicted nodes are pruned. It is
    documented that `try_acquire_now` keeps the room of a waiting load
    that will itself be refused, until that load is judged (within 5 s),
    so a Reset in that window is refused and can be sent again.
  - **Tool:** `examples/load_peak_report.rs` prints, for each checkpoint,
    the peak this build declares to a worker of each capability set.
    `scripts/qa/load_peak_old_vs_new.sh` puts it beside what release #194
    declared (it builds a five-line example on #194's API in a detached
    worktree). Both read a checkpoint in one streaming pass.
- [x] `2026-12-23` Follow-up 6, brought into the stack (the
  coordinator's decision): a dense load is charged the morphology the
  import restores or builds on its synapses, as a sparse load already was.
  The gap was the shared brain's case (24-30 GB peaks against the 8x
  floor). Local, with SHAs and results below.
  - **Exact counts at write time.** Every snapshot records the synapses
    of each weight matrix in an additive field, `present_synapses`
    (`w_in`, `w_hh_fwd[l]`, `w_hh_bwd[l]`, `w_hh_rec[l]`, `w_out`): a
    dense matrix's non-zero weights, a sparse one's CSR entries. Both
    writers fill it (`Runner::snapshot` and the streaming export, which
    write the same bytes). An older build ignores it, and the snapshot
    fingerprint leaves it out, so mixed builds fingerprint a checkpoint
    alike. A merged UI projection recounts it after a merge.
  - **Older snapshots.** The metadata pass, which already counted the
    non-zero values of `w_in`, the recurrent matrices, `w_out` and the
    forward matrices while skipping them, now counts the backward ones
    too. That is the same streaming pass, off the cluster lock, storing
    nothing, so no second pass is needed. Its result is kept once per
    checkpoint already: the orchestrator estimates a backup's peaks when
    it registers the file, and the catalog entry (with the file's sha256)
    keeps them. An entry registered before the upgrade keeps its #194
    figures until the network's next owner backup (every 15 minutes by
    default). The pass's time on the shared brain's checkpoint: 17.8 s for
    the 2.57 GiB checkpoint of 11 Dec (13 MB resident, release build on
    the laptop), 11.3 s for a 1.92 GiB one of the same day.
  - **Never every cell.** A matrix's count is the larger of the recorded
    count and the counted one (a skeleton snapshot's shape-only matrices
    keep the recorded counts of the morphology it stores). A matrix with
    neither, absent from the file, is charged no morphology, and the
    metadata pass logs a `[warn]` naming it: the payload floor covers it.
    The old fallback (every cell of a forward or backward matrix, which
    for BANC's 18,189-square layers was about 89 GB) is gone.
  - **A stored morphology is restored, not rebuilt.** The import restores
    the morphology a snapshot stores (`runtime_state.morph`) as it is, and
    rebuilds one from the weights only without it. So the synapses a
    restored network routes are that morphology's records, not its
    matrices' present synapses. On the shared brain's 11 Dec checkpoint
    (`use_morphology` off) the two differ by a factor of about 500,000:
    48 records against 23,490,141 non-zero weights. Charged by its
    weights, that load was given 7.68 GiB of morphology it never
    allocates (#194 charged every dense cell, about 14 GB). Now:
    - The metadata pass counts the records (the length of
      `runtime_state.morph.synapses`) in the same walk that already
      censused the stored morphology. The count is exact and costs no
      extra pass.
    - A load that stores a morphology is charged the larger of its records
      at 352 B and its decoded census, steady (round 3: their sum). Its
      import transient and its export copy are charged by the records, at
      least the census.
    - A load that builds its morphology is charged per matrix by its
      present synapses, as above.
    - `morph: null` counts as no stored morphology, as the import reads
      it. Before, the metadata said it stored one.
    - A matrix without a count is warned about only when the import builds
      the morphology on it.
    - `load_peak_report` prints, for each checkpoint, the present-weight
      count, the stored records and the path the estimate takes
      (restored, built or none). `mem_audit --counts-only` checks the
      metadata's record count against its own census.
  - **Growth after the load is not admission's.** Admission covers the
    load's peak. A restored morphology then grows by evolution (with
    `morpho_growth_enabled`), and a network grows cells. That growth is
    covered by the node's memory pacer (`monitor::Pacer`, one for each
    network's step loop on a node; `NM_RESOURCE_PACING`), against the
    tighter of the cgroup limit and host memory:
    - **Warn**, when headroom is under the larger of twice
      `NM_MEM_RESERVE_MB` (1 GiB by default) and a tenth of the limit, or
      memory PSI avg10 is at least 10 %. It slows steps, and
      `shed_optional_work` stops cell growth (`growth_allowed` in
      `Runner::step`) and warm-copy refreshes.
    - **Critical**, when headroom is under the reserve. It holds steps.
      After `NM_PRESSURE_CRITICAL_GRACE_S` (30 s) it pauses the network,
      keeping its state, and resumes it after a settling period that
      doubles on relapse.

    The cgroup limit (the node's `MemoryMax`) is the last resort. Gap:
    morphology evolution (new synapses and arbor, `morpho_allowed`) is not
    shed at Warn. It stops only at Critical, when steps are held, or at
    the realtime policy's ceiling, which applies only with
    `NM_REALTIME_IPC` (`NM_REALTIME_MORPHO_MAX_SYNAPSES`, 200,000).
    Proposed as follow-up 7.
  - **The rate.** `ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE` = 352 bytes a
    synapse (384 B from the round-3 decisions, below), at morphology
    format 1 (`ESTIMATE_DENSE_MORPH_FORMAT`: a build whose format differs
    does not compile until the rate is measured again). Measured by the
    allocation test with its counting
    allocator: two networks of 2 x 400 cells routed on their dense
    weights, at hidden densities 0.02 and 0.08 (about 14,000 and 52,000
    synapses, neither near a power of two, where a vector grown by
    doubling would swing the slope). Built (`Runner::new`): 337 B a
    synapse added, the presence counters included. Loaded from their
    snapshots, which store the morphology, less what the rest of the
    model charges for the growth (the presence counters): 212 B (round 3:
    339 B, once neither load routes a point-only reconstruction). Between
    0.02 and 0.1 the build gave 328 B. The constant is about 4 % above
    the larger, for the spread of the random weights, and the test
    requires it to cover both. The loaded figure is now taken per stored
    record. A restored morphology is charged this rate for each record,
    however its matrices load. (The ~270 B first seen was a rough figure
    from the gap in the failing test.) Sparse loads keep their own rate
    (336 B, fitted on BANC and the male CNS).
  - **Configured builds.** `estimate_configured_runner_bytes` takes the
    neuron model and charges the morphology `Runner::new` routes on the
    weights `build_network` draws (each matrix's expected count with four
    standard deviations more, and the output fan-in the I/O floor may
    add). An AARNN network that routes through its morphology is charged
    none: its build zeroes the weights. Every distributed AARNN load runs
    that way, so the orchestrator charges a bare configuration as the
    worker builds it. For the same reason, the configured runner of the
    legacy load path (`Runner::new` before a dense import, on a worker
    without the import shell) is charged its weights only (round 3: for a
    full AARNN load; a load of another model is charged its morphology
    too). An earlier
    draft charged it morphology routed on those weights, about 559 GB for a
    BANC-sized configuration. That would have made such networks
    unplaceable on #194 workers during the rollout. The legacy-path test
    caught it.
  - **The decoded configuration.** The census now counts the snapshot's
    `net` with the rest: the minimal network's decoded snapshot was 12.7
    KB short of it under default features.
  - **Results:** local commit 416f3f77 on 5cb89a7e (not pushed). Targeted
    suites through cool-run, `--test-threads=2`:
    - check (all features, every target): clean;
    - allocation test, all features: passed, the strict S3 check
      included. Dense morphology: 337.9 B per present synapse built
      (14,080 to 52,322), 210.9 B per stored record loaded (13,369 to
      51,800), against 352 B charged. Loaded runner (model 3): 27.7 MB
      measured, 116.2 MB modelled (49.1 MB without the base term). The
      restored morphology's census sets its charge there: generous, as
      the census is;
    - runner, refusal and estimate tests: 291 passed;
    - distributed, node-load, preload and placement tests: 448 passed;
    - default features: check clean (the library, binaries, tests and
      the two tools; `examples/celegans_depth_probe` needs the morphology
      features and does not build without them, as before the stack),
      allocation test passed (the decoded configuration closed its
      12.7 KB gap);
    - no new warnings on changed lines, under either feature set.

    The release tools at 416f3f77, on the two local 11 Dec shared-brain
    checkpoints, read-only:
    - The 2.57 GiB one: pass 18.0 s, 12.8 MB resident; 23,490,141
      present weights, 48 stored records (5.6 MiB decoded); path
      `restored`. Steady 0.58 GiB, import peak 4.27 GiB with the text,
      export 5.08 GiB. Declared 20.56 GiB to every set, which is the
      floor. `mem_audit` agrees on the 48 records.
    - The 1.92 GiB one: pass 11.8 s; 16,651,050 present weights, 48
      records. Peak 2.78 GiB (2.99 GiB on the legacy path). Declared
      15.38 GiB, the floor.

    So for these checkpoints the model is far below the 24-30 GB that the
    20 Dec loads reached, and only the floor covers them. Check (a) on the
    live checkpoint shows whether its stored morphology has grown since:
    a full AARNN load restores it with `use_morphology` and
    `morpho_growth_enabled` forced on, routes only through it, and grows
    it.

    The first run caught two faults from the earlier follow-up 6 draft:
    the legacy configured runner's morphology (above), and a test that
    compared two configurations which both route through their
    morphology.
- [x] `2026-12-23` Fourth review of the stack (round 3, `416f3f77`): one
  blocker, three should-fix items and nine nits, all fixed locally
  (SHA and results at the end of this entry).
  - **Blocker: a refused Reset was superseded by a later Start or Repeat.**
    This was S1's fix reopening round 1's finding 2, a silent shard
    desync. The orchestrator ignored a refusal older than its last control
    of any kind, and a worker cleared it on any later Start, Reset or
    Repeat. A Reset and a Start in one heartbeat: the worker refused the
    Reset for room, applied the Start and cleared the refusal, so the
    other shards were rebuilt, this one kept its old state, and nothing
    alerted. (A Repeat only rewinds a runner, so it rebuilds nothing
    either.) Now (round 4 narrows both stamps, D22):
    - the orchestrator keeps a second stamp per network,
      `last_rebuild_issued_ms`: the network-wide Reset (either control
      path), a New (either path), and a checkpoint sent to every node by a
      configuration update. Only a refused Reset older than the last
      rebuild is ignored. A Start, Stop or Repeat never supersedes one,
      and nor does the orchestrator's own Stop for a refusal;
    - a worker clears a refusal by receipt order, not by stamp. A network's
      commands run in arrival order in its lane
      (`node_loads::run_command_lanes`), so a Reset applied after the
      refusal, or a load that replaced the shard's runner (a checkpoint
      imported into a fresh runner, or a fresh load of the network),
      clears it whatever its stamp. That also covers an orchestrator that
      failed over with its clock behind the last one. A Start, Stop or
      Repeat, a configuration applied in place, a placement-only or
      repeated load, and a failed import leave it reported;
    - an unload no longer clears it either (a change from S1). Placement
      may move the refusing node's shard away in the same batch, and the
      moved state is the one that was not reset. The refusal is reported
      for the rest of its window (`NM_LOAD_REFUSAL_REPORT_SECS`, 15 min).
      The cost: an orchestrator that fails over within that window, after
      the operator has reset the network again, stops it once more and
      alerts. That is conservative, never silent;
    - clock assumption, documented on `note_control_refusals`: a stamp is
      the issuing orchestrator's wall clock, compared only with that
      orchestrator's own stamps. A new orchestrator holds none, so it acts
      on any refusal still reported, and one whose predecessor's clock ran
      ahead treats those refusals as newer. Both give a stop and an alert
      at worst;
    - tests: a Reset refused then Started in one batch, end to end (the
      worker keeps the refusal, the orchestrator stops the network on
      every node); refused then Repeat, Start and Stop; refused then a
      Reset that fits, stamped earlier (the failover clock); a checkpoint
      load, a placement-only and a repeated load, an unload and a fresh
      load; on the orchestrator, a later Reset or New on either path
      supersedes and a later Start, Repeat or Stop does not, and a fresh
      orchestrator acts whatever the stamp.
  - **Should-fix 2: the legacy charge held only for full AARNN loads.** A
    #194 worker's `Runner::new` of a load that names another model (not
    `load_runs_full_aarnn`) keeps the weights it draws and routes its
    morphology on them. `LegacyBuild { FullAarnn, AsConfigured(model) }`
    now says what the legacy path builds. `AsConfigured` adds
    `configured_morphology_synapses(net, model)` x (352 + 40) B to the
    configured runner. The figure is threaded through `with_held_payload`,
    `LoadNeed::of`, and the owner-backup catalog entry, which is computed
    at registration with the network's registry model (an operator's
    catalog import, whose model is not known, is charged as full AARNN).
    The worker's full-AARNN forcing is one shared function now
    (`runner::run_as_full_aarnn`), used by the worker, by
    `configured_build_bytes` and by the estimate.
  - **Should-fix 3: the allocation test's legacy path was not the
    worker's.** `load(.., legacy)` now builds what the worker builds: the
    snapshot's configuration run as full AARNN, and, as a third path, a
    load of the LIF model on the configuration as it is.
  - **Should-fix 4: the realtime policy was read from the estimating
    process.** Whether `NM_REALTIME_IPC` or `NM_REALTIME_DISABLE_MORPHO`
    skips a morphology build is the importing worker's setting, not the
    orchestrator's. The estimates no longer read it: the bound assumes
    the build runs (for an import's built morphology and for a configured
    build's).
  - **Nits:**
    - 5: a stored morphology whose per-layer somas, axons or dendrites do
      not match the topology is rebuilt on every weight
      (`resize_io_morphology`) when an I/O resize follows the import. The
      metadata pass does not read those per-layer counts, and only an
      incompatible legacy import writes such a file. Documented as covered
      only by the payload floor. The coordinator accepted this on 23 Dec
      and the detection is not to be built;
    - 6: a restored morphology is charged its decoded census plus 352 B a
      record for the routing caches built on top of it, summed (was the
      larger of the two);
    - 7: `estimate_configured_runner_bytes` and the legacy configured
      runner use the configuration `Runner::new` builds
      (`runner_network_config`) throughout: a clumping design may add
      layers;
    - 8: the layer-pair counts multiply saturating;
    - 10: the metadata pass's warning for uncounted matrices is said at
      most once a minute, with the number held back;
    - 11: `examples/mem_audit.rs` uses `ESTIMATE_MORPH_BYTES_PER_SYNAPSE`
      (now public) instead of 336;
    - 12: `scripts/qa/load_peak_old_vs_new.sh` refuses an existing
      `$WORK/old` that is not at `OLD_REV`, and its header gives the cost
      (two release builds with all features) and the system libraries
      `--all-features` links;
    - 13: the point-only reconstruction an import routes for a snapshot
      that stores none is charged (steady, its copy and its JSON in an
      export): 1 KB a connection, its present synapses, within its budget
      (`NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS`, else the network's
      recorded request, else 50,000; 0 is no limit). Above the budget,
      with every matrix counted, none: the import counts first and builds
      nothing. The budget is read from this process's environment, as the
      worker's: a deployment sets it alike on every node.
  - **Pre-deploy check (a), by the coordinator** (`mem_audit` at
    `416f3f77`, import shell, 5 steps, 26 GiB cap, on the production
    checkpoints copied 23 Dec):
    - shared L0 b1436 (4.07 GiB payload, sparse): decoded 6.77 GiB; import
      peak 6.93 GiB (estimate 10 % above); steady 1.91 GiB (+7 %); export,
      text held, 10.90 GiB (+13 %). Payload plus decoded, 10.84 GiB,
      matches the report's own-path peak;
    - tenant b895 (2.63 GiB, dense): import 6.28 GiB (+4.6 %); steady 3.62
      GiB (+4.2 %); export, text held, 21.77 GiB (+17 %; 10.4 GiB of it
      pretty JSON);
    - shared L1-2 b1437 (2.77 GiB, sparse): import 3.96 GiB (+11 %);
      steady 0.83 GiB (+16 %); export 5.21 GiB (+14 %);
    - `malloc_trim` gives nothing back on these, and the RSS high-water
      mark sits below the heap peak.

    So on the new path every estimate is at or above the measurement, and
    the 8x floor (32.56, 21.05 and 22.16 GiB declared) leaves about 2-3x
    slack. The 8.4-10.5x peaks of 20-22 Dec were #194's dense path; this
    stack does not change what is declared for it.
  - **A finding from the allocation test.** With the reconstruction now
    charged, its rate measurement moved: at the lower density (about
    14,000 synapses) the import built a point-only reconstruction, and at
    the higher (52,000, above the 50,000 default budget) it did not. That
    drop had depressed the loaded slope. Measured with neither load
    routing one, a restored morphology takes 339 B a record (not the 212 B
    recorded above), against 352 B charged: about 4 % margin, as for the
    build (338.6 B). The restored charge now adds the decoded census on
    top, so its own margin is larger. (The round-3 decisions below raise
    the rate to 384 B, about 13 % margin.)
  - **Results:** local commit `f9ca62c4` on `416f3f77` (not pushed).
    Targeted suites through cool-run, `--test-threads=2`:
    - check (all features, every target): clean;
    - allocation test, all features: passed. Dense morphology 338.6 B per
      present synapse built (14,074 to 52,511) and 338.9 B per stored
      record loaded (13,343 to 51,979), against 352 B. Every load path is
      covered: model 3, model 0 run as full AARNN, and model 0 of a LIF
      load (85.8 MB measured peak; 189.5, 194.6 and 220.8 MB modelled).
      The measured peak is the same on all three: the fixture peaks while
      its text and decoded copy are both live, before the configured
      runner is built, so the legacy build's own term is covered but not
      stressed;
    - runner, refusal and estimate tests: 296 passed (the three new
      refusal tests and the reconstruction test included);
    - distributed, node-load, preload and placement tests: 449 passed;
    - default features: check clean, allocation test passed;
    - no new warnings on changed lines, under either feature set.
- [x] `2026-12-23` The coordinator's round-3 decisions, and one small
  change (SHA and results at the end of this entry):
  - **D21 accepted** (Decision Log): an unload does not clear a refused
    Reset.
  - **The dense morphology rate rises from 352 B to 384 B**
    (`ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE`). That one constant charges
    a built dense morphology, a restored morphology's records and the
    legacy configured build; there is no separate record rate. It was
    measured at 338.6 B built and 338.9 B loaded, so 384 B is about 13 %
    above the measurement (352 B was about 4 %). An under-charge costs an
    OOM, and an over-charge costs a little packing. The sparse rate
    (`ESTIMATE_MORPH_BYTES_PER_SYNAPSE`, 336 B, against 325-326 B measured
    on BANC and the male CNS) is unchanged. No test pinned 352: the tests
    read the constant. The change is a separate commit on top of
    `f9ca62c4`, so the reviewer can see it.
  - **Nit 5:** documenting it is accepted. The detection is not to be
    built.
  - **Follow-up 9** is added below. It is high priority and its own PR,
    straight after this stack.
  - **Results:** local commit `30d2f400` on `f9ca62c4` (not pushed).
    Through cool-run, `--test-threads=2`: the allocation test (all
    features) passed, measuring 340.7 B built and 340.8 B loaded against
    384 B charged; the runner, refusal and estimate filters passed (296).
- [x] `2026-12-23` Fifth review of the stack (round 4, `f9ca62c4` and
  `30d2f400`): no blockers, and the round-3 fix is confirmed. Two
  should-fix items of one class (a silent shard desync) and one nit were
  fixed locally (SHA and results at the end of this entry):
  - **1: a configuration's checkpoint counted as a rebuild that may not
    happen.** A checkpoint that a configuration update sent every node
    stamped `last_rebuild_issued_ms`. So `note_control_refusals` ignored
    a Reset refused before it, and marked it seen. But the refusing node
    may keep its shard. The same biology is a no-op there. A failed
    import keeps the running state. A load refused for room leaves the
    running copy as it was, and that is likely, because the Reset was
    refused for room. Now only a later Reset or New supersedes a refused
    Reset at the orchestrator, and the configuration path no longer
    stamps a rebuild (D22).
  - **2: a worker cleared a refused Reset on loads the orchestrator does
    not count as rebuilds.** It cleared, by receipt order, on any load
    that replaced the runner: node-local loads, placement loads, and loads
    issued before the Reset. But for loads, arrival order is not issue
    order:
    - a newer load takes a queued one's place (main.rs,
      `queue_received_worker_command`);
    - a load that arrives while the network's load is in flight is
      dropped and delivered again later.

    Now (`ShardRebuild::supersedes`) a worker clears a refused Reset only
    in two cases:
    - a later Reset is applied. This goes by receipt order, as before:
      a worker never drops, replaces or re-delivers a control;
    - a load replaces the runner, and that load is stamped as a New
      issued after the refused Reset.

    A New's loads on the `apply_network_control` path now carry its stamp
    (`control_issued_at_ms`, which every load left at 0 before). A New
    sent through `update_network` is loaded by placement, and placement's
    loads are not stamped. That New still supersedes the refusal at the
    orchestrator, but the worker reports the refusal until its window
    ends. A failover within that window stops the network again, with an
    alert, as D21 accepts.
  - **Nit 13: a worker's own admission did not charge its own
    reconstruction budget.** `configured_load_bytes` charges only a bare
    configuration's build. A checkpoint's import was charged the declared
    peak, and the orchestrator estimated that peak's point-only
    reconstruction under its own `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS`.
    A worker set to 0 (no limit) routes the whole connectome against a
    charge of none: BANC's 720,000 connections, about 0.7 GiB at 1 KiB
    each. Now:
    - a load carries `PointReconstructionDemand`
      (`runner::PointReconstructionCharge`): the connections with no
      limit, whether every matrix is counted, the recorded budget, and
      the connections charged;
    - the figure comes from a held payload's metadata, or from an owner
      backup's catalog entry (`BackupEntry::point_reconstruction`, written
      with the entry's peaks);
    - the worker's `load_command_bytes` adds whatever its own budget routes
      beyond the charge, and never subtracts.

    Placement still charges each node as the orchestrator's setting
    routes. It assumes the setting is the same on every node, and a
    worker that routes more refuses the load rather than running out of
    memory. Entries written before this change carry no figure, so their
    peaks stand.
  - **Nit: the orchestrator's own copy is controlled outside its lane.**
    This predates the stack. It is recorded as follow-up 10.
  - **Catalog imports default to full AARNN:** left as documented.
  - **Tests added:**
    - a configuration's checkpoint, first a no-op and then a load refused
      for room, supersedes no refused Reset, and the refusal still stops
      the network on every node;
    - loads delivered out of issue order never clear a refused Reset:
      one delivered again, one that replaced a queued load, a node-local
      load, and a load after an unstamped Reset;
    - the worker test is updated, so that only a later New's load clears
      a refusal;
    - the reconstruction charge under another budget, in the runner and
      in distributed (by reference, and from a catalog entry).

    The worker's command futures are boxed in these tests, because
    several of them on the test thread's stack overflowed it.
  - **Results:** local commit `4a35f75f` on `30d2f400` (not pushed).
    Through cool-run, `--test-threads=2`, all features:
    - check of every target: clean;
    - control refusal tests: 10 passed;
    - runner, refusal and estimate filters: 299 passed;
    - distributed, node-load, preload and placement filters: 452 passed;
    - allocation test: passed, at 340.1 B built and 340.1 B loaded
      against 384 B. It ran before the last test-only and log-only edits.

    Default features: the check is clean. There are no new warnings on
    changed lines.
- [ ] Follow-ups from the review, in this order, one small PR each,
  tests first:
  1. the #199 X64 flake: make the runner-against-runner parity tests
     synchronous (`set_morpho_async(false)`). The step kernel already
     draws per runner (see Surprises, corrected 23 Dec), so a per-runner
     generator is not the fix;
  2. automatic resolution of a refused split: a forced restore of the
     receiver from the latest owner backup, or a stop-copy handoff;
  3. an eligibility pre-check in `migrate_network` before it pauses;
  4. cached verdicts for refused regroups;
  5. an owner promotion that also supersedes the fallback warm acquire;
  6. done in the stack (entry above): a dense load's morphology is charged
     per synapse (its stored records, or the present synapses its build
     routes). What remains is lowering the 8x payload floor. It is checked
     by the allocation test and by a production `memory.peak` for each
     import, after pre-deploy check (a) has compared the charge with the
     shared brain's measured 24-30 GB;
  7. pause morphology evolution at the pacer's Warn band, as cell growth
     already is (`morpho_allowed` reads `shed_optional_work`), resume it
     automatically at Normal, and log and count each pause. Today a
     restored morphology can grow until Critical holds its steps. Kept
     out of the M7.2 stack: its own PR, after the growth-force PR (every
     AARNN load forces growth on). It changes behaviour under pressure,
     so the coordinator confirms it with the owner before it merges;
  8. charge an owner backup its real export cost. The export-peak
     estimate models the text-held `export_network_json` path, but owner
     backups stream (`StreamedSnapshotExport::Serialise`: a counting pass,
     then chunks, no text held), so they cost the steady heap plus one
     snapshot copy. Wherever placement charges an owner the export peak it
     over-charges: for the tenant network about 25.5 GiB against about
     7 GiB. Not changed in the M7.2 stack (check (a), 23 Dec);
  9. a Reset marks the network's earlier owner backups as replaced
     (`mark_network_replaced`, D7), as a New and a configuration update
     already do. Today a Reset leaves those backups as restore points, so
     a later restore from the owner-backup store (after a node is lost,
     say) can bring back the pre-Reset state. High priority: its own PR
     straight after the M7.2 stack. Not implemented in the stack
     (coordinator, 23 Dec);
  10. control the orchestrator's own copy of a network in its command
      lane. Today the orchestrator applies a control to the copy it runs
      directly: `apply_network_control` takes its lock with `try_write`,
      and `update_network` applies the action once the cluster lock is
      released. Both are outside `node_loads::run_command_lanes`, so the
      control is not ordered with the loads queued for that copy. This
      predates the M7.2 stack and is not changed in it (round 4, 23 Dec).
- [ ] M1, M2, M3: one small draft PR each.
- [ ] M1-M11.

## Validation and acceptance

- **Unit and property tests.**
  - The named tests in M0-M10.
  - Simulator properties over at least 1,000 seeds per scenario, with the
    failing seeds saved.
  - The decision digest is stable for a fixed seed.
- **Orchestrator tests.** In-process workers, using the existing fixtures,
  with deterministic fault points (no sleeps; fake clock where possible).
- **Production evidence**, recorded here for each step:
  - shadow decision logs (M4);
  - step rates before and after each move: steps/min per network, from
    step_watch;
  - memory peaks per node: cgroup `memory.peak` around each import;
  - cutover pause per move;
  - rollbacks and their reasons;
  - Gail mirror accepted/rejected and latency, before and after any move on
    or beside a protected network.
- **Acceptance of the whole plan:**
  - no pins in config or code;
  - at least one proactive move of each kind in production:
    - a warm copy;
    - an unprotected owner;
    - BANC;
    - a shared-brain layer, using the delta cut;
  - each with its recorded benefit, no OOM, and no Gail degradation (no rise
    in rejections, and p95 latency within 2 %);
  - no flapping over 7 days, meaning at most the bound of moves per unit;
  - the import-peak model within ±15 %;
  - a sub-shard split exercised in the simulator and, after the Pi 5 plan's
    M4, on the cluster.

## Rollout, compatibility and rollback

Order:

0. **Done 22 Dec 17:22Z:** the coordinator removed the layer pins on the
   deploy side (swarmhpc #452). The placement was unchanged.
1. **M0** (bug fixes, no flag). Order of work: M0a (#195), M0b (failing test,
   then the fix), M0c, M0d (import priority), then the
   `mem_audit --counts-only` tool (M7.1). One
   small draft PR each.
2. **M1, then M2** (observe only; additive proto).
3. **M3** (pure).
4. **M4**, shadow for at least 48 h.
5. **M5**, warm moves.
6. **M6**, owner moves: the fleet networks first, then BANC.
7. **M7**, at any time, as early as possible: it widens every later choice.
8. **M8**, the shared brain.
9. **M9 and M10**.
10. **M11**.

Before the M7.2 stack (#203's branch) is rolled out, the coordinator runs
two checks:

- **(a) The shared brain's dense loads.** They peaked at 24-30 GB, 8.4 to
  10.5 times the payload, against the 8x floor. The stack now charges
  them per synapse (follow-up 6). Run `examples/load_peak_report` (and
  `mem_audit --counts-only`) on its latest checkpoint with the final
  stack. The report prints the stored records beside the present
  weights, and the path: `restored` means the morphology is charged by
  its records. If the declared peak is under about 30 GB, the stack is not
  rolled out as is. First find what the measured 24-30 GB holds and
  calibrate on it:
  - the dense rate, if the stored records are many;
  - the term that misses it, if they are few, for the morphology cannot
    be the cause then. A higher floor for dense checkpoints that
  store a morphology is the fallback, only if the counts cannot support
  the per-synapse charge before the rollout. A floor raised for every
  dense load would also overcharge nao_0 and tenant networks, which store
  little morphology.
- **(b) Nothing running becomes unplaceable.** For every production
  checkpoint (the shared SNN's layer groups, nao_0, tenant-aarnn), run
  `scripts/qa/load_peak_old_vs_new.sh` on the latest owner backups. It
  prints the peak #194 declared, beside the peaks this stack declares to a
  #194 worker (set 0, during the rollout) and to an upgraded one (set 3).
  Compare each with the load budgets of the hosts that run or could run
  it. Any checkpoint that no host fits blocks the rollout until it is
  resolved.

Compatibility:

- **Proto fields are additive.** Old workers report zeros, which the policy
  reads as unknown. It never moves a unit proactively onto or off a node
  whose capability bits are missing.
- **Owner term.** A new field. An old worker ignores it, so owner moves need
  the capability bit on both nodes.
- **Persisted records gain optional fields.** Old records load with defaults.

Rollback:

- `NM_PLACEMENT_PROACTIVE=off` returns to today's reactive placement.
- `NM_PLACEMENT_FREEZE=1` stops moves at once.
- A migration in flight rolls back through its record.
- Pins are still honoured until M11.
- No step requires a worker restart. Any restart of the orchestrator or a
  worker follows the quiet-restart policy and is the coordinator's call.

## Risks and mitigations

- **Flapping, or noisy step times driving moves.**
  - Mitigation: EWMA, the sustain window, minimum residence, the threshold
    for a return move, the token bucket, and the simulator's properties.
- **A move loses learning.**
  - Mitigation: the source keeps its paused state until the target is
    verified, v1 cuts the exact state, and M0b closes the handoff/D7 gap.
- **Two owners for a moment.**
  - Mitigation: the source pauses before promotion, the term fences the old
    owner, and relay frames from a stale term are rejected.
- **The target's import slows the networks already on it**, as layer 0 lost
  8 % beside BANC's import and residence.
  - Mitigation: the predicted contention is part of the gate, Gail first
    vetoes, imports prefer nodes without protected owners, and import
    threads are limited during the import.
- **The 46 GB model is wrong in either direction.**
  - Mitigation: M7.1 measures before M6 moves BANC.
- **Orchestrator restart, or cpu-f loss, mid-migration.**
  - Mitigation: the persisted record and adopt-on-start (M10). Relocating the
    control plane is the coordinator's deploy work.
- **Signal overhead.**
  - Mitigation: RTT probes are 30 s pings of a few bytes, and demand
    summaries are aggregated in the gateway.
- **Warm copies growing on their own** (11 Dec finding).
  - Mitigation: verify in M5 that warm copies are not stepped (Pi 5 plan
    M1). A warm copy that has grown is not a valid cut-A base.
- **Laptop thermal limits.**
  - Mitigation: heavy suites run on gpu-b's slice, one job at a time.

## Surprises & Discoveries

- `2026-12-22`, the log spam.
  - What happened: the "load layers ..." line came from
    `plan_backed_node_load`, which announced and *recorded* every planned
    load before the caller decided to hold it back (refused, or already
    queued).
  - Side effects:
    - the record's issue time changed on every pass, so the load-source file
      was rewritten on every pass for each refusing node;
    - a held-back copy refresh took the network's single copy-refresh slot,
      which could starve other nodes' refreshes.
  - Fixed in M0a.
- `2026-12-22`, the autoscale handoff: `migrate_network` hands its final
  state to the held payload, but with D7 restores on, `plan_load` prefers the
  catalog's owner backup to the held payload. Confirmed by M0b's failing
  test: the moved network landed at step 40 (the last backup), not 65 (the
  cut).
- `2026-12-22`, contiguous layer ranges: the worker's active range is
  min..max+1 (`layer_range_for_active_layers`), so a non-contiguous owner set
  makes two writers. Confirmed by M0c's sweep: the planner's retain step gave
  the home host [0, 2] for layers [40, 400, 40] on hosts [10, 1].
- `2026-12-22`, the Gail path runs through the orchestrator: mirror input
  enters through the orchestrator address, and the orchestrator relays spikes
  (`stream_spikes` excludes the sender). The orchestrator's host is therefore
  part of the shared brain's latency.
- `2026-12-22`, a second pin list: autoscale has its own
  (`NM_AUTOSCALE_PINNED_NETWORKS`).
- `2026-12-22`, no MCP: aarnn_rust has no MCP endpoint.
- `2026-12-22`, the estimate charges every cell of a dense matrix in a
  network that loads sparse, but the import routes one morphology synapse
  per non-zero weight (M7.1).
- `2026-12-22`, M7.1: BANC's production checkpoint is a placeholder.
  - Its configuration says six hidden layers of 18,189 initial cells,
    stored dense.
  - It stores one layer of 18,189 cells and five of one.
  - Its recurrent matrix (18,189 square, 2.5 GB) and that matrix's
    presence counters are all zero.
  - Its only weights are 1,993 in `w_hh_fwd[0]`, and its stored
    morphology has no synapses.
  - `Runner::new` of that configuration, which every dense load built
    before importing, is 39.4 GiB of the modelled 45.6 GiB import peak.
    That explains the 46-53 GB measured on cpu-e. M7.2a removes it.
- `2026-12-22`, `ControlUpdate::Reset` rebuilds a network with
  `Runner::new(initial_config)`.
  - After an import, `initial_config` is the imported network's
    configuration, so a Reset of BANC would build the 39.4 GiB configured
    network.
  - Reset is not admitted through the estimate. Not changed; it needs a
    decision of its own.
- `2026-12-22`, two PR runs failed Verify (X64) on tests outside their
  change. ARM64 passed both.
  - #199: `node_preload::tests::shell_preload_matches_full_build_preload`
    differed after 3 steps; it passed 30 of 30 times locally on the
    M7.2a-M7.2c stack.
    - The assertion after the import passed, so the import itself
      matched. The likely cause (not proven) is the stepping.
    - Corrected on 23 Dec: global draws are not the cause.
      - The step kernel seeds the thread's generator from `Runner::rng`
        when it starts and copies the state back when it ends
        (`run_legacy_biological_kernel`).
      - So its global `fastrand` draws are already per runner, even with
        two runners stepped in turn on one thread.
    - The likely cause is asynchronous morphology.
      - It is on by default with the `ui` feature, which an
        `--all-features` test build enables.
      - `Morphology::evolve` runs on a thread, and its result is applied
        whenever it is ready, so two runners can apply it at different
        steps.
      - The node_preload parity tests do not call
        `set_morpho_async(false)`, as the other bit-exact tests do.
  - #197: a web UI `router_access_tests` request timed out.
- `2026-12-23`, BANC re-measured by the coordinator with the #203 build,
  on checkpoint b762:
  - Modelled import peak: 6.17 GiB. Admission charges 15.3 GiB, which is
    now the 8x payload floor.
  - The density rule is "not applied: routed morphology (use_morphology)",
    although the checkpoint holds no morphology synapses.
    `density_rule_blocker` blocks on the configuration flag, not on
    morphology that is actually present.
  - Export peak: 14.4 GiB, of which 8 GiB is the pretty-JSON buffer.
  - Two candidates for later milestones, not started:
    - let the density rule apply when the morphology holds no synapses;
    - stream the export rather than build an 8 GiB pretty-JSON buffer.
- `2026-12-23`, `device_blocker` refuses the GPU for any network with sparse
  weights. So a network that loads sparse by its density (M7.2b) moves to
  the CPU. Production natives run without OpenCL today, so nothing changes
  now. The GPU-aware work must lift this, or keep density-sparse matrices
  dense on a GPU node.
- `2026-12-23`, a latent risk under the cluster lock. These sites decode
  `NetworkStatus.config_json` under the lock with no size cap:
  - `build_heartbeat_view` via `resolve_network_sensory_ingress_owner`;
  - `alert_unmatched_shadow_routes`;
  - the external sensory ingress helpers;
  - `collect_autonomous_transition_plans`.

  Every writer stores a configuration there, so this is not a problem
  today. If a checkpoint ever reached that field, the heartbeat view would
  decode it on every rebuild.
- `2026-12-22`, the import-peak model disagrees with itself:
  - the audit model gives about 5-9 GB for BANC v888 counts;
  - #194 modelled 46 GB;
  - cpu-e measured about 53 GB.

  M7.1 resolves this.

## Decision Log

- **D1, 22 Dec: where the policy lives.**
  - Decision: a new pure module, `placement_policy.rs`, beside autoscale. It
    shares autoscale's event history, dry-run and metrics glue.
  - Alternatives considered:
    - extending `hierarchical_sharding.rs`: rejected, because the planner
      answers "fits", not "should move";
    - using `placement_controller.rs`: rejected for now, because its types
      (`LogicalTag`, `ShardId`, `PlacementPlan`) belong to the stable
      executor. Its policy fields are mirrored, so the configuration matches
      when the paths converge.
  - Approval: pending coordinator review.
- **D2, 22 Dec: pins.**
  - Decision: pins remain a deprecated compatibility input. They are honoured,
    logged as deprecated, and removed in M11. There is no new pin mechanism,
    and the only override is the freeze switch.
  - Authority: owner directive of 22 Dec, and the coordinator.
- **D3, 22 Dec: admission stays hard.**
  - Decision: admission stays hard and separate (#194). Cost never overrides
    it.
  - Authority: the #194 incident.
- **D4, 22 Dec: Gail first.**
  - Decision: Gail first is a constraint with ε = 2 %, not a weight.
  - Authority: the owner's direction of 8 Dec (Gail priority).
- **D5, 22 Dec: catch-up on the `Runner` path.**
  - Decision: cuts, not log replay. v1 is pause and cut for networks that are
    not protected; v2 is the delta cut for protected ones.
  - Consequence: fast-biological, not deterministic-reference. A causal-log
    fast-forward waits for the stable executor.
  - Spec conflict: none. This is spec 15.8 without a write-ahead log, with the
    limit recorded.
- **D6, 22 Dec: sub-shards.**
  - Decision: sub-shard state comes from the Pi 5 plan's M3/M4. There is no
    parallel mechanism here.
- **D7, 22 Dec: what M0a records.**
  - Decision:
    - a load-source record means "the load last sent", so a planned load that
      is held back is not recorded;
    - a load already queued is recorded as before.
  - Persisted format: unchanged.
- **Coordinator review, 22 Dec:** the plan is approved, and D1-D7 are approved.
  The open items were settled as follows.
- **D8, 22 Dec: default thresholds.**
  - Decision: min_rel 15 %, residence 1800 s, sustain 600 s, 4 moves an hour,
    1 migration at a time.
  - Each is environment configuration and is shown in every explanation
    (`NM_PLACEMENT_MIN_BENEFIT_PCT`, `NM_PLACEMENT_MIN_RESIDENCE_S`,
    `NM_PLACEMENT_SUSTAIN_S`, `NM_PLACEMENT_MOVES_PER_HOUR`,
    `NM_PLACEMENT_MAX_CONCURRENT`).
  - Authority: the coordinator's review.
- **D9, 22 Dec: BANC beside layer 0 at −8 %.**
  - Decision: allowed only as a last resort, because no other node can admit
    BANC's import peak.
  - It raises an alert, deduplicated, that repeats only when its inputs change.
  - The policy proposes leaving as soon as any eligible node without a
    protected owner can admit the peak, and shadow mode must show that "would
    move".
  - This is a reactive-admission exception and does not weaken D4: a
    proactive move that puts a network beside a protected owner and slows it
    by more than 2 % stays forbidden.
  - Authority: the coordinator's review.
- **D10, 22 Dec: v1 pause budget.**
  - Decision: `NM_PLACEMENT_MAX_PAUSE_MS` defaults to 60000 for networks that
    are not protected.
  - The pause is predicted from the measured warm import. If BANC is over
    budget, it waits for M7 or M8.
  - Authority: the coordinator's review.
- **D11, 22 Dec: Gail demand.**
  - Decision: polled. The orchestrator makes a read-only
    `GET /internal/llm-mirror/activity` every 30 s with a service token. A
    timeout or error means "unknown", and the protected weight floor applies.
  - Reason: no new write surface on the orchestrator, and a failure is safe.
  - Authority: the coordinator's review.
- **D12, 22 Dec: BANC import-peak target.**
  - Decision: BANC must be admissible on at least one node without a
    protected owner. At today's caps that means within gpu-a's allocatable
    budget, about 16 GB (15,960 MB measured on 21 Dec).
  - To be confirmed or revised once M7.1 has measured.
  - Authority: the coordinator's review.
- **D13, 22 Dec: M7.1 runs without an import.**
  - Decision: `mem_audit --counts-only` streams the snapshot and holds nothing,
    because a full import (about 53 GB) cannot run anywhere safe today.
  - Authority: the coordinator's review.
- **D14, 22 Dec: the morphology estimate is corrected only after the
  measurement.**
  - Decision: `--counts-only` changes no admission number. Counting present
    synapses rather than cells is its own PR, after the coordinator has run
    the tool on BANC's checkpoint. The corrected model must still cover the
    53 GB measured on cpu-e unless the measurement explains that peak
    otherwise.
  - Why: an under-estimate is how the 20 Dec out-of-memory cascade happened.
  - Authority: the coordinator, 22 Dec.

- **D15, 22 Dec: every snapshot load imports into an import shell
  (M7.2a).**
  - Decision: a dense snapshot gets `Runner::import_shell_for(&net)`,
    which records the I/O defaults `Runner::new(net)` would set. The
    estimate charges one cell a layer before the import.
  - Why: nothing else of the configured runner survives an import, and
    the parity test shows it.
  - Authority: the coordinator's M7.2a brief.
- **D16, 22 Dec: storage by density (M7.2b).**
  - Decision: `w_in`, recurrent and `w_out` matrices load sparse under
    5 % non-zero and from 64 MiB dense, whatever `weight_storage` says.
  - The rule does not apply with routed morphology, or with import
    rewiring of a network file.
  - `Snapshot::loads_sparse` stays by storage, so the runner a load
    builds is unchanged.
  - A network sparse only by density keeps the dense per-cell charge.
  - Why 5 %: sparse holds 25 B a synapse running against 8.125 B a dense
    cell, a crossover near 32 %. 5 % keeps a 6.5x margin for the sparse
    form's other costs.
  - Authority: the coordinator's M7.2b brief; the threshold is my choice,
    for review.
- **D17, 22 Dec: a regroup that would lose learned state is refused
  whole (#198).**
  - Decision: refuse the whole regroup, rather than move only the safe
    layers. A partial regroup still leaves two writers and moves state for
    nothing.
  - At the planner, capacity and candidacy are not re-checked after the
    regroup, because they broke the load-grace test. Memory stays gated by
    the load budget and admission (#194).
  - Authority: the coordinator's review brief; the choice is mine, for
    review.

- **D18, 23 Dec: a Reset is admitted, not rebuilt from the snapshot.**
  - Decision: a Reset still builds `Runner::new(initial_config)`, a fresh
    network of the initial configuration. It is first admitted into the
    node's load budget, without waiting, and refused when it does not fit.
  - Rejected: rebuilding from the initial snapshot through a shell.
    - That would change what a Reset means: it would restore the learned
      state the snapshot holds instead of starting fresh.
    - It would also need the snapshot kept on every node (BANC: 2 GB) or
      fetched again.
  - Not waiting: a Reset runs under the network's lock (and, from
    `apply_network_control`, under the cluster lock), so it must not wait
    for loads.
  - Authority: the coordinator's review brief, which allowed either and
    asked for the reason.
- **D19, 23 Dec: the import shell's sparse branch is kept; the change
  would have had no effect.**
  - Finding: the review asked for `import_shell_for(net)` in both branches
    of `try_for_snapshot_import`. For a sparse snapshot, that would give the
    shell the I/O defaults (feedback map, growth I/O targets) of `net`,
    whose growth `LoadNetwork` forces on.
  - Checked, correcting an earlier claim that every sparse connectome in
    production would get new I/O targets:
    - No production connectome takes the sparse branch. The male CNS and
      FAFB load dense (their configurations set no `weight_storage`, so
      dense), and both have growth on in their own configurations.
    - FAFB and BANC are disabled in the fleet defaults, and the male CNS
      is not a fleet network.
    - The import installs the snapshot's own `net` on both branches, so
      `LoadNetwork`'s forced growth never reaches a snapshot load. For a
      snapshot saved with growth on, D19 changes nothing.
    - The newest backups of the four live networks (shared SNN, `nao_0`,
      `tenant-aarnn`, `drosophila_banc_0`) all have growth and morphology
      growth on (the coordinator's read-only check).
  - Decision: closed, no effect. The code is kept, and the doc of
    `try_for_snapshot_import` no longer claims that the sparse branch
    matches `Runner::new(net)`.
- **D20, 23 Dec: every AARNN load forces growth on.**
  - The real question behind D19: should a saved "growth off" survive a
    load? The owner's standing directive of 11 Dec answers it: growth is
    an absolute must on every AARNN network.
  - Decision: every AARNN-type load forces `growth_enabled` and
    `morpho_growth_enabled` on. This covers a snapshot on the dense or the
    sparse branch, a restore, an import and a preload.
    - Each network's own ceilings are always honoured
      (`max_total_neurons`, the C. elegans cap of 302).
    - A load that turns a saved "off" on logs one `[warn]` line naming the
      network.
    - Other neuron models are left alone.
  - The forcing happens before the shell takes its I/O defaults, so the
    dense and sparse branches get the same I/O targets.
  - Delivered as its own small PR off `main`, not in the M7.2 stack.
  - Authority: the owner's directive of 11 Dec; the coordinator, 23 Dec.
- **D21, 23 Dec: what supersedes a refused Reset.**
  - Round 3 found that S1 let any later control (a Start, a Repeat)
    supersede a refused Reset, which left the refusing node's shard out of
    step with no alert.
  - Decision: only a rebuild supersedes one.
    - On the orchestrator, by stamp: a later Reset, New, or checkpoint sent
      to every node (`last_rebuild_issued_ms`). Round 4 narrowed this to
      a Reset or a New (D22).
    - On a worker, by receipt order: a Reset applied after the refusal, or
      a load that replaced the shard's runner. The worker never compares
      stamps, so an orchestrator whose clock is behind after a failover
      still clears it. Round 4 narrowed the loads to a New's, by its stamp
      (D22).
    - An unload no longer clears it: placement may move the shard that was
      not reset to another node in the same batch. The refusal is reported
      until its window ends. The cost is a second stop, with an alert, if
      the orchestrator fails over within that window after the operator
      has reset the network again.
  - Alternatives considered: clearing on an unload, as S1 did and as
    round 3 suggested (rejected: a shard moved off in the same batch hides
    the desync); stamping loads so a worker can tell a network-wide
    rebuild from a migration (not needed once clearing goes by receipt
    order).
  - Approval: accepted by the coordinator, 23 Dec (round-3 decisions).
    An unload that does not clear a refused Reset errs on the safe side.
    The worst case is a second stop, with an alert.
- **D22, 23 Dec: only a Reset or a New supersedes a refused Reset, and a
  worker clears one on a load only by the New's stamp.**
  - Round 4 found two ways in which D21 still let a shard drift silently:
    - a configuration's checkpoint counted as a rebuild that the refusing
      node may not apply;
    - a worker cleared a refusal on any load that replaced the runner,
      and loads do not arrive in the order they were issued.
  - Decision:
    - On the orchestrator: a later Reset or New (`last_rebuild_issued_ms`).
      A checkpoint that a configuration update sends every node no longer
      counts.
    - On a worker, either of two:
      - a Reset applied after the refusal, by receipt order (a worker
        never drops, replaces or re-delivers a control);
      - a load that replaced the runner and is stamped as a New issued
        after the refused Reset (`ShardRebuild::supersedes`). A New's
        loads carry its stamp.

      Never a node-local, placement or configuration load, and never a
      load when the refused Reset was not stamped.
  - Cost: some rebuilds leave the refusal reported until its window ends.
    One is a New sent through `update_network`, which placement loads
    with unstamped loads. Another is any rebuild the worker cannot tell
    apart from an ordinary load. If the orchestrator fails over within
    the window, it stops the network again, with an alert. It is never
    silent.
  - Alternatives considered:
    - comparing stamps for Resets too. Rejected: an orchestrator that
      failed over with its clock behind would keep stopping the network
      until the window ends;
    - a flag on loads instead of the stamp. Rejected: the stamp also
      orders a New's load that is delivered again.
  - Approval: pending coordinator review.

## Outcomes & Retrospective

Nothing yet.
