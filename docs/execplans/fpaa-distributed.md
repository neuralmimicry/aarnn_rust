# Distributed FPAA access and the software-to-hardware route

This ExecPlan is a living document maintained under `.agent/PLANS.md`. Keep `Progress`, `Surprises & Discoveries`, `Decision Log` and `Outcomes & Retrospective` current as work proceeds.

## Purpose and observable outcome

The owner's directive (5 Dec 2026, about 10:45 UTC): "aarnn_rust as a fully distributed system that any of its nodes should be able to make use of the FPAA accelerators wherever they sit on the network, whether physically on the same host running an aarnn node as the physical fpaa hardware or even if the aarnn node is across a network connection and the fpaa's are remote hosted. The ideal is that over time more and more functionality of aarnn will be migrated from software to hardware circuits for scalability, performance, density, power efficiency whilst retaining full biomimicry capability of the overall system, towards AGI. therefore, design-in this route and ensure the neuralmimicry infrastructure prompts when it needs the extra hardware and where, to achieve the goals."

Two further owner directives the same morning shape the design:

- **11:00 UTC, full capacity before scaling:** "each fpaa may have sufficient capacity to permutations of: multiplexing of aarnn signals from multiple concurrent aarnn nodes (whether for the same single neural network or not), multiple identical circuits for parallelism, different circuits on the same fpaa at the same time to be able to carry out multiple kernels in parallel etc, exploiting the full capabilities of each fpaa before scaling requires additional units."
- **11:05 UTC, stacked boards:** the Pi.Ka is a Raspberry Pi HAT and several (the owner thinks up to 8) can be stacked on one Pi; the gateway and pool are designed for N boards per host from the start.

When this plan is complete:

- **Any node, any board.** An AARNN node on any host uses FPAA oscillators on its own host or on any other host, through an `fpaa-gateway` on each FPAA host. Locality is preferred (same host, then the lowest measured round trip).
- **The board stays safe.** `pika serve` stays loopback-only and keeps the hardware, its safety rules and its local auto-heal. The gateway forwards only `status`, `band` (when allowed), `rhythm` and `measure`, and only under a lease.
- **Failures are ordinary.** A remote board, a lease or the network failing moves the affected layers to software through the orchestrator's existing fallback path; the run continues and stays replayable.
- **The estate is told what to add and where.** Gateways heartbeat to the AMES hub; nodes report their FPAA demand there (served, unserved, wanted kernels including unbuildable ones, round trips). The hub turns these into recommendations with host labels ("add a Pi.Ka-class board at cpu-d", "decode kernel K"), which the estate recommender, Gail's critique and Conductor procurement consume.
- **Every FPAA is used fully before another is bought.** Capacity is counted in resources (CABs, and later op-amps, capacitor banks, comparators and IO cells); several circuits, different or identical, run on one chip for several nodes; one running circuit serves several compatible consumers (shared leases); time division is an explicit, overhead-accounted mode. Packing efficiency and consumers per circuit are reported per board, and the hub recommends another unit only when packing and sharing are exhausted and demand is still unmet.
- **Stacks of boards.** A host's gateway serves up to `FPAA_GATEWAY_STACK_MAX` (8) Pi.Ka boards, each with its own `pika serve`, worker and health; board ids are `host:index`.
- **The route to hardware is explicit.** Every kernel function has a stage on the ladder Software → FpaaVerified → DedicatedPcb → Asic, gated by a functional verdict **and** a separate biological-fidelity verdict, with its hardware share reported per node.

## Specification authority and traceability

From `docs/specifications/distributed-whole-brain-emulator-v1.1.md`:

| Invariant / section | Requirement | How this plan meets it |
|---|---|---|
| INV-002 | Events carry logical time, never arrival time. | Unchanged path: commands carry `effective_tick`; a remote measurement's network age raises `staleness_ticks` (declared, not used for timing). |
| INV-008 | Replay is independent of scheduling and transport order. | The applied-event log stays the replay source; hardware, gateways and the network are never consulted on replay. Decisions against healthy boards are deterministic per node (test `two_nodes_share_one_gateway_with_deterministic_decisions`); round-trip-dependent ranks are kept out of the decision log. |
| INV-015 | Peripheral samples keep capture time and uncertainty. | Measurements carry `uncertainty_hz` and `age_ms` (transport time rounded up to a quantum); the command records the total staleness. |
| INV-017 | Peripheral access is explicit, scoped, revocable and visible. | Opt-in (`AARNN_FPAA_ORCHESTRATOR=pool`); `service_access` `fpaa:use` per principal; leases scoped to (principal, node, slots, band, kernel) with TTL; `fpaa:control` revokes any lease and has an emergency stop; leases listed in gateway status, metrics and hub heartbeats; every grant, release, expiry and revocation is logged. |
| §11.7 Device placement | I/O gateway work is a separate resource class; peripheral endpoint ≠ compute enrolment. | The gateway is enrolled as a peripheral endpoint only (no compute). Nodes stay compute enrolments; their FPAA use is a lease, not a placement change. |
| §12.1 | Each brain owns its peripheral bindings and active actuator leases. | Leases are taken per node and reported with `brain_id`; a node's leases end with it (released on drop, else on TTL expiry). |

## Prerequisites and phase boundary

- `feat/fpaa-orchestrator` (this branch's base): the orchestrator crate, the runner seam, circuit provenance. aarnn_rust #70 (merged): `pika serve` `rhythm`/`band`.
- The AMES hub (`ames-web`, contract v1.1, built in parallel) provides `POST /api/ames/v1/fpaa/boards/heartbeat`, `GET /api/ames/v1/fpaa/boards` and `POST /api/ames/v1/fpaa/demand`. The gateway and nodes work without it (no discovery, no reporting).
- The swarmhpc deploy role (another agent) installs `fpaa-gateway` on FPAA hosts and sets the node environment.
- No distributed-phase gate is bypassed: the orchestrator still drives only a local runner's layer fields; shard and component scopes stay rejected.

## Scope

- `crates/aarnn-fpaa-orchestrator`:
  - `src/gateway.rs` + `src/bin/fpaa-gateway.rs`: the gateway (axum/tokio), its configuration, board worker, rate limits, metrics and hub heartbeat.
  - `src/lease.rs`: lease rules.
  - `src/access.rs`: `service_access` authentication.
  - `src/remote.rs`: `RemoteFpaaBoard`.
  - `src/pool.rs`: `FpaaPool`, `PoolSpec`, hub registry discovery.
  - `src/demand.rs`: demand reports.
  - `src/mock_pika.rs`: a `pika serve` stand-in (tests; `FPAA_GATEWAY_BACKEND=sim`).
  - Core changes: `FpaaBoard::{release, inventory, locate, links}` (defaults keep old boards unchanged), `Measurement::age_ms`, ranked `SlotTable`, `DemandSnapshot`, `MigrationRoute`/`MigrationStage`/`FidelityGate` in the catalogue, `FpaaReproduction::{board_id, host}`.
- `src/fpaa_link.rs`: `pool[:ARGS]`, node identity, demand reporting, analogue-kernel demand from the runner.

## Non-goals

- Running anything other than the four sanctioned operations remotely. Programming, healing, sweeping and raw writes stay on the FPAA host, in `pika serve`.
- Driving FPAA IO pads or carrying spikes over the network to the FPAA.
- mTLS (deferred; see Risks).
- Building the hub's recommendation engine, the estate recommender, Gail critique or Conductor procurement (other agents; this plan defines what they receive).
- Real-hardware runs (another agent holds the crowpi2 hardware window).

## Repository orientation

- Workspace root `aarnn_rust`; the crate is a workspace member, not a default member. `fpaa-gateway` is a second binary of the crate.
- New crate dependencies, all already in `Cargo.lock` through the main crate: `axum 0.8`, `tokio 1`, `reqwest 0.13` (`blocking`, `json`), `sha2 0.10`, `getrandom 0.3`.
- Node identity reuses the distributed runtime's `NM_NODE_ID`/`AARNN_NODE_ID` (`src/main.rs`), so leases, placement and demand name the same node; hosts are short names, as in the swarmhpc inventory.
- Tests: `crates/aarnn-fpaa-orchestrator/tests/distributed.rs` (gateways and nodes over loopback HTTP, mock `pika serve`, mock Customers, recording hub), unit tests in each new module, `src/fpaa_link.rs` tests in the main crate.
- Commands:
  - `CARGO_BUILD_JOBS=4 systemd-run --user --scope -q -p MemoryMax=10G cargo test --locked -p aarnn-fpaa-orchestrator`
  - `... cargo test --locked --features fpaa-orchestrator --lib -- fpaa_link`
  - `... cargo clippy --locked -p aarnn-fpaa-orchestrator --all-targets -- -D warnings`

## Architecture and safety constraints

```text
AARNN node (any host)                          FPAA host
  Runner <-> OrchestratorFieldSource             fpaa-gateway  :7980 (LAN)
  Orchestrator thread                              auth (service_access fpaa:*)
    FpaaPool                                       rate limits, body caps, validation
      RemoteFpaaBoard --HTTP (bearer)----------->  lease table (TTL, queue, fair share)
        lease renewal thread                       board worker (bounded queue, deadlines)
      PikaServeBoard (local, no gateway)             -> pika serve 127.0.0.1:7979
    demand snapshot -> demand reporter                 status | band | rhythm | measure
          |                                         heartbeat task
          +--POST demand--> AMES hub <--heartbeat---+
                            registry, capacity, recommendations{kind, where, why, evidence}
                              -> estate recommender (swarmhpc), Gail critique, Conductor procurement
```

**Security model.**

- **`pika serve` is loopback-only** and is the only owner of the board. The gateway refuses a non-loopback `pika serve` address and so must run on the FPAA host. A node with a board on its own host either uses that host's gateway (normal case) or, with no gateway there, `local=ADDR`.
- **The gateway exposes four operations**, structurally: its board-worker operation enum has no other variants and its router no other routes. `band` is forwarded only with `FPAA_GATEWAY_ALLOW_BAND=1`. Requests are validated against the gateway's reach and the lease's band.
- **Authentication** is the shared `service_access` contract by Gail's mechanism (Customers `/api/session` with the bearer token; only an explicit `fpaa` entry grants; no human fallback; service accounts need their own entry). Levels: `observe` (status), `use` (leases and operations), `control` (revoke, emergency stop). Results are cached 30 s (denials 5 s, outages not cached). `dev_token` (static, hashed, constant-time compared) is for development and logs a warning; `off` is accepted only on a loopback listener.
- **Lease scoping**: a lease belongs to the principal that took it; another principal sees it as absent. Operations must name a CAB (rhythm, band) or chip (measure) the lease holds. A CAB is held exclusively, or shared under the agreement rule; the chip-wide clock band moves only for a chip's sole holder; at most one CAB per chip is measurable.
- **Bounded work**: 16 KiB bodies, unknown fields refused, per-address and per-principal token buckets, a bounded board queue (503 when full), a start deadline per board request (never sent late), and a lease re-check just before the board is touched.
- **INV-017 visibility and revocation**: status (observe), heartbeats (hub), metrics and the gateway's log show every lease; `fpaa:control` revokes any lease (`DELETE`) or all of them (`POST /fpaa/v1/admin/stop`, refusing new leases until `resume`).
- **Honesty**: a gateway with the simulated backend reports `hardware: false`; nodes never claim hardware before a gateway says so; circuit records name their board and host.

**Resources, packing and sharing.**

- **Resource model.** Each board's CAB layout is configured (`FPAA_GATEWAY_CABS`: `chip:cab=circuit[:measured]`) and listed in the status with each CAB's circuit, measurability, state, consumers and setpoint, so the routing-decode work can add circuits per chip without code changes. A chip has four CABs; at most one CAB per measured output drives it (one output, IO5P, with Okika `4osc`; two, IO5P and IO5N, with the two-slot primary, DD-015). Op-amps, capacitor banks, comparators and IO cells are reserved fields in `resources_total` until the decode exposes them.
- **Kernel demand.** `catalogue::ResourceDemand` per kernel: CABs per instance, the circuit they must hold, whole-chip or not, measured output needed, shareable, and an optional TDM profile. `fpaa_rhythm`: one measured `sine_oscillator` CAB, shareable, no TDM. Analogue kernels: whole-chip primaries (their `fpaa/okika` manifests export primary configurations), not servable remotely until a primary composes them.
- **Packing.** Exclusivity is per CAB, not per chip. A lease may ask for a count; the table joins compatible shared circuits first, then takes free matching CABs best-fit (the chips already most used), keeping whole chips free. A `band` change (chip-wide clock) needs the requester to be the chip's only holder.
- **Shared, multiplexed leases.** A shared lease states `target_hz` and `tolerance_pct` and joins a running circuit whose value lies within its tolerance, whatever node or network holds it. A change applies only inside every holder's tolerance band (agreement); a holder whose wish is refused but which is still within tolerance of the running value keeps it; otherwise the change is refused with a free CAB to split onto. Every consumer receives the measured value; a second consumer within the reuse window gets the same measurement with its age. Consumers are counted per circuit. Amplitude and phase stay per consumer, applied by each Runner.
- **Time division.** Explicit (`time_shared`), off by default (`FPAA_GATEWAY_TDM`), and refused unless the kernel declares a switch profile with overhead under `FPAA_GATEWAY_TDM_MAX_OVERHEAD` (0.25). AMES measured 84–97 % save/restore overhead for neuron emulation; no kernel declares a profile today (a continuous oscillator cannot be time-shared without breaking each consumer's rhythm).
- **Stacks.** One `pika serve` per board (`FPAA_GATEWAY_PIKA_ADDRS`), or one service for several boards (`ADDR#board=K`, refused unless `FPAA_GATEWAY_PIKA_MULTIBOARD=1`, because an older service would ignore the board field and drive board 0). Each board has its own worker thread (parallel across boards) and health; an unusable board's CABs leave leasing while the others stay. Board ids `host:index`; gateway chips are numbered across the stack; slots name `board_id` and `local_chip`; heartbeats go out per board with `stack_index`, `stack_positions_used` and `stack_positions_max`. The per-board electrical addressing (chip-select lines, jumpers, reset/activate) is being researched; `crates/aarnn-an231` pin handling is unchanged.

**Placement and locality.**

- A pool's members are the local board (if any), explicit gateways (`gateways=URL[#CHIPS]`, the `#CHIPS` pin lets an operator partition a board between brains) and the hub registry's live boards. Members join; their chips get global ids once, best first.
- The pool offers only CABs holding the kernel's circuit (measured output when needed). Slots are ranked: same host 0, remote 1000 + round-trip ms, a CAB other nodes hold +500 (+100 for a shared circuit when the node shares), unusable member +100000. The orchestrator's slot table takes the best-ranked free slot, so a layer lands on this host's FPAA when it can, else the nearest.
- A gateway's own host name decides locality (a loopback endpoint may be a tunnel).
- Ranks follow measured round trips, so only slot-set changes are recorded as decisions; rank changes are applied silently and visible in demand reports.

**Failure modes.**

| Failure | Effect | Recovery |
|---|---|---|
| Gateway unreachable | Pool marks the member unusable after one failed call or probe; its slots fail at once; orchestrator backs the chips off (exponential) and the layers fall back to software rhythms with the same parameters. If no member is usable, the catalogue marks the FPAA rhythm unavailable. | Probed again on backoff (probe period × 2^n, ≤ 60 s); usable again → slots eligible after the chip backoff. |
| `pika serve` down or board needs heal | Gateway status reports it; leases refused 503 `board_unusable`; node member unusable as above. | `pika serve` heals locally; gateway status poll (2 s) sees it. |
| Lease expired or revoked | Next write or measure gets 404/410; the lease is marked lost; fallback as above. | The next selection leases again (queued if another node holds the chip). |
| Slot held by another node | 409 `slot_busy`; this node queued; chip backs off; layer stays in software. Counted as unserved demand. | The chip is reserved for the first node in its queue when freed (20 s). |
| Timeout on a write | Error, never re-sent (it may have reached the board); fallback. | Normal re-selection. |
| Network latency | Measurement age (transport time, rounded up to 5 ms) raises `staleness_ticks`. | — |
| Hub down | Gateway heartbeats and node demand reports fail and are counted; nothing blocks; discovery keeps the boards it knows. | Next interval. |
| Node dies | Its leases expire after the TTL (30 s) and the chips go to the next node in the queue. A clean shutdown releases them at once. | — |
| Orchestrator worker panics | Unchanged: every driven layer is cleared; the pool's renewal threads give the leases back when the board is dropped. | — |

**The migration ladder (designed in).**

```text
Software -> FpaaVerified -> DedicatedPcb -> Asic
```

- `catalogue::MigrationRoute` per kernel: the function it implements, its qualified stage, the functional verdict for the next rung, a separate `FidelityGate` (verdict, biological reference, criterion), blockers, and whether the next rung may serve it as a trial.
- `advance()` refuses unless the functional verdict **and** the fidelity gate pass and no blocker remains: never on function alone.
- Trial service: a function may run on the next rung's substrate before it qualifies (the FPAA rhythm today), with measured fitness deciding selection and every outcome logged and replayable. Trials supply the gates' evidence; they do not advance the stage.
- Gates per rung:

| Rung | Functional verdict | Fidelity gate | Typical blockers |
|---|---|---|---|
| Software → FpaaVerified | AMES functional verdict measured on the FPAA (held-out, tolerance) | AMES fidelity evaluator against the biological reference (bio_mismatch ≤ 1 on held-out stimuli), plus closed-loop network fitness with the FPAA no worse than software across pre-registered seeds | an undecoded routing bank; frequency-only coupling |
| FpaaVerified → DedicatedPcb | the PCB built from the circuit log's netlist, measured (frequency/transfer within tolerance; ngspice agreement) | the same fidelity criteria on the PCB, including amplitude and distortion (the current netlist reproduces frequency and quadrature, not amplitude) | a stable improving circuit (`ames_fpaa_pcb_candidates`), BOM and cost review |
| DedicatedPcb → Asic | silicon (or post-layout simulation signed off) meets the PCB's functional verdict | fidelity on silicon; drift and temperature within the biological tolerance | volume demand across the estate, design review |

- Today: `layer_rhythm` is at Software with a passing functional verdict on the Pi.Ka and fidelity NOT ESTABLISHED (frequency only), served on the FPAA as a trial; the seven analogue kernels are at Software, not tested, blocked by the undecoded CAB routing.
- **Hardware share** per kernel per node (instances served by hardware ÷ all instances of its function) is in every demand report, so the hub's `migration` view and `ames_hw_migration_share{kernel}` show the estate's progress.

**How the estate is told when and where to add hardware.**

1. Gateways heartbeat every 10 s: board, host, endpoint, slots, leases, health, kernels available.
2. Nodes report demand every 30 s: layers served and unserved, `kernels_wanted` (including unavailable kernels, one instance per hidden layer that runs them in software), round trips to each board, hardware share, migration stage.
3. The hub aggregates by host and node and emits `recommendations{kind, where, why, evidence}`:
   - **The packing rule.** Recommend another FPAA unit (`add_fpaa_board`) at host X **only when** packing and sharing are exhausted on the boards X's nodes can reach (packing efficiency at or above the threshold, 0.85 by default, from the per-board heartbeats) **and** demand is still unmet across the assessment window (nodes' `layers_wanting_fpaa_unserved`, which already counts only misses after the gateway packed and shared, and gateways' `waiting_nodes` and capacity refusals). Otherwise recommend `pack_or_share`, naming the free CABs or the compatible demands that could share a running circuit; it is not a purchase. A host with a free stack position (`stack_positions_used < stack_positions_max`) gets "stack another Pi.Ka on host X" before "add a host". Low `physical_utilisation` with high packing efficiency means the primaries expose too few circuits: recommend composing a denser primary (routing decode), not hardware.
   - `add_fpaa_board` at host X also when nodes there are served only by remote boards whose round trip is above threshold (locality), subject to the same packing rule on X's own boards;
   - `decode_or_build_kernel` K when demand for K exists and no board offers it;
   - `dedicated_pcb` for circuit Y near nodes Z when a hardware circuit has a stable improvement;
   - `alternative_circuit` when a better circuit is logged for a context.
4. The estate recommender (swarmhpc, another agent) uses the `where`/`host` labels ("add a Pi.Ka-class FPAA board at host cpu-d"); Gail critiques the recommendation; Conductor turns accepted ones into procurement work items. No purchase is automatic.

## Milestones

1. **Board seam and migration route.** Trait extensions with defaults, ranked slot table, measurement age, demand snapshot, catalogue migration route, circuit location. Proof: existing tests unchanged (simulate digests), new unit tests.
2. **Gateway.** Leases, auth, validation, limits, board worker, metrics, heartbeat, `--check`. Proof: gateway integration tests against the mock `pika serve`.
3. **Node side.** `RemoteFpaaBoard`, `FpaaPool`, discovery, locality ranking, failure fallback. Proof: pool and fallback integration tests.
4. **Demand reporting and runner wiring.** `DemandReporter`, `fpaa_link` `pool` mode. Proof: demand integration test, `fpaa_link` tests.
5. **End to end.** Two orchestrator runtimes sharing one gateway, deterministic per node. Proof: `two_nodes_share_one_gateway_with_deterministic_decisions`.
6. **Real hardware** (deferred, needs the crowpi2 window): `fpaa-gateway` on crowpi2 in front of `pika serve`; a node on cpu-b in pool mode; leases, rhythms, measurements, a hardware circuit record with `board_id`/`host`; heartbeat and demand visible in the hub.
7. **mTLS** between nodes and gateways (deferred).
8. **Resources, packing, sharing, TDM and stacks** (directives of 11:00 and 11:05). Proof: `lease::tests` (packing by CAB, sharing with agreement, explicit TDM, unusable boards), `two_boards_on_one_host_are_one_gateway`, `shared_leases_multiplex_one_circuit_across_nodes`, `packing_fills_free_cabs_and_time_division_is_explicit`.
9. **Intra-node sharing** (deferred): layers of one node sharing a circuit inside the orchestrator (one layer per slot today; sharing is across nodes, at the gateway).

## Progress

- [x] `2026-12-05 11:30Z` Milestone 1: `FpaaBoard::{release, inventory, locate, links}`, `Measurement::age_ms`, `SlotTable` ranks/`update`, `DemandSnapshot`, `MigrationRoute`, `FpaaReproduction::{board_id, host}`. Existing tests (including `tests/simulate.rs` digests) unchanged.
- [x] `2026-12-05 12:30Z` Milestones 2–4: gateway, leases, access, remote board, pool, demand, mock `pika serve`, `fpaa_link` pool mode.
- [x] `2026-12-05 13:10Z` Milestone 5: the two-node end-to-end test passes; the per-node digests matched across six consecutive full-suite runs.
- [x] `2026-12-05 14:30Z` Milestone 8: CAB-level resources, packing, shared leases with agreement and measurement reuse, explicit TDM, N boards per host with per-board heartbeats. 65 unit + 15 distributed + 3 simulate tests pass, three consecutive runs.
- [ ] Milestone 6: real-hardware smoke test on crowpi2 (needs the hardware window).
- [ ] Milestone 7: mTLS.
- [ ] Hub side (ames-web, another agent): registry, demand ingestion, recommendations; then an end-to-end check against the real hub.

## Validation and acceptance

All commands in the repository root, wrapped in `CARGO_BUILD_JOBS=4 systemd-run --user --scope -q -p MemoryMax=10G`. Results are recorded in `Outcomes & Retrospective`.

- `cargo test --locked -p aarnn-fpaa-orchestrator`: unit tests (lease rules, auth parsing, gateway configuration and safety checks, pool parsing and ranking, demand body, migration gates, mock protocol) and `tests/distributed.rs`:
  - `two_nodes_contend_for_one_slot_and_the_queue_decides_the_next_holder`
  - `leases_expire_without_renewal_and_survive_with_it`
  - `auth_is_required_and_scoped`
  - `remote_operations_are_refused_on_unleased_slots_and_only_sanctioned_ops_reach_the_board`
  - `requests_are_rate_limited`
  - `service_access_tokens_are_checked_with_customers`
  - `heartbeats_reach_the_hub_and_a_missing_hub_never_blocks`
  - `remote_board_leases_renews_measures_and_gives_back`
  - `pool_prefers_the_same_host_then_the_lowest_round_trip`
  - `a_remote_failure_moves_layers_to_software_and_shows_as_unmet_demand`
  - `two_nodes_share_one_gateway_with_deterministic_decisions`
  - `demand_reports_reach_the_hub_and_failures_are_only_counted`
  - `two_boards_on_one_host_are_one_gateway`
  - `shared_leases_multiplex_one_circuit_across_nodes`
  - `packing_fills_free_cabs_and_time_division_is_explicit`
- `cargo test --locked --features fpaa-orchestrator --lib -- fpaa_link`.
- `cargo clippy --locked -p aarnn-fpaa-orchestrator --all-targets -- -D warnings`; `rustfmt --check` on every touched file.

## Rollout, compatibility and rollback

- Additive everywhere: the trait methods have defaults (existing boards unchanged), `Measurement::age_ms`, `FpaaReproduction::{board_id, host}`, `KernelSpec::migration`, `RuntimeConfig::demand` and the new `RuntimeStats` fields are `serde(default)`; zero ages are not serialised, so existing decision digests are unchanged.
- Circuit record ids from a located board are prefixed with the board id (records from a local board keep their ids). Schema stays 1; older records parse.
- Deploy order: `fpaa-gateway` on FPAA hosts (Customers service account with `fpaa:use` for nodes, `fpaa:observe` for the hub and dashboards, `fpaa:control` for operators), then the hub, then nodes with `AARNN_FPAA_ORCHESTRATOR=pool`.
- Rollback: set nodes back to `pika`/`software`/`off`; stop the gateway. Leases expire on their own.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| Bearer tokens over plain HTTP on the LAN | Tokens are Customers service-account tokens with only `fpaa` scope; LAN only; mTLS is milestone 7. Put the gateway behind the cluster's TLS ingress when it crosses an untrusted segment. |
| A node holding chips forever | TTL with renewal; per-node maximum; fair share while others wait; control revocation and emergency stop. |
| Several nodes under one service account bypass per-node limits by inventing node ids | Per-principal rate limit; operators issue one service account per host or brain; a per-principal slot cap is a small follow-up if needed. |
| Network jitter making runs non-reproducible | Replay uses the applied-event log; ranks stay out of decisions; measurement ages are quantised. |
| Remote measurement latency stalls the orchestrator thread | Timeouts (5 s writes, 30 s measurements); fast failure for unusable members; the runner is never blocked (frames queue, 65 536 deep in pool mode). |
| The hub recommending hardware on thin evidence | Recommendations carry `why` and `evidence`; Gail critiques; procurement is a Conductor work item for a human. |

## Surprises & Discoveries

- The gateway answered status before its first board check, so a pool started against it could see "not ready" for a moment and make timing-dependent early decisions. Status now checks the board first. Found by the end-to-end determinism test.
- Ranks derived from round trips first appeared in the inventory decision text, which would have made decision digests depend on network jitter. They are now kept out of the log.
- A loopback gateway endpoint is not proof of the same host (SSH tunnels); the gateway's own host name decides once it is known.
- reqwest's blocking client enters a runtime in debug builds; every blocking call is made from the orchestrator's own threads, and clients are created there, never in an async context.

## Decision Log

- **DD-001, 2026-12-05.** HTTP/JSON (axum) for node↔gateway rather than extending the JSON-lines protocol of `pika serve` over the network. It reuses the estate's auth, metrics and ingress conventions and keeps `pika serve` loopback-only and unchanged.
- **DD-002, 2026-12-05 (superseded by DD-010).** One node per chip: a measurement reads the chip's output.
- **DD-010, 2026-12-05 (owner directive 11:00).** Exclusivity per CAB with a configured circuit and measurability per CAB; at most one measured CAB per chip (the measurement constraint of DD-002, kept where it belongs). Several circuits, different or identical, share a chip for several nodes.
- **DD-011, 2026-12-05.** Sharing is decided at the gateway by tolerance bands: joiners must accept the running value; changes must be inside every holder's band; refused changers split onto a free CAB. Amplitude and phase stay per consumer (applied by each Runner), so only frequency must agree.
- **DD-012, 2026-12-05.** Time division is explicit and refused unless enabled and the kernel's declared switch overhead is under a ceiling; no kernel declares a profile today.
- **DD-013, 2026-12-05 (owner information 11:05).** N boards per host: board ids `host:index`, one worker per board, gateway chips numbered across the stack, one heartbeat per board with stack positions. A multi-board `pika serve` is opt-in only, pending the addressing research.
- **DD-014, 2026-12-05.** The hub recommends another unit only when packing and sharing are exhausted (packing efficiency at or above 0.85) and demand is still unmet; otherwise `pack_or_share`.
- **DD-003, 2026-12-05.** Global chip numbering inside the pool, so the orchestrator core (selection, slot table, commands) is unchanged; `locate` maps back for provenance.
- **DD-004, 2026-12-05.** Remote network age is the transport time (round trip minus gateway time), rounded up to a 5 ms quantum: an honest upper bound that does not jitter per packet, converted to ticks on the real-time assumption a physical oscillator requires.
- **DD-005, 2026-12-05.** Writes are never re-sent after a timeout, at either end: the node does not retry; the gateway drops a request that could not start before its deadline and re-checks the lease before touching the board.
- **DD-006, 2026-12-05.** Unserved demand counts only capacity or availability misses (no free oscillator, board unusable, lease refused, hardware failure), never a selection that preferred software, so the estate is not told to buy hardware the network does not need.
- **DD-007, 2026-12-05.** `kernels_wanted` lists all seven analogue kernels, counted one instance per hidden layer running them in software (configurable with `AARNN_FPAA_WANT`; config routes to the FPAA always count), so the hub can rank which kernel to decode or build next.
- **DD-008, 2026-12-05.** A migration stage never advances on function alone: the fidelity gate is a separate verdict. Trial service on the next rung is allowed and gathers the evidence.
- **DD-009, 2026-12-05.** Members join a pool and are never renumbered or removed; an unusable member fails fast. This keeps decisions stable and the slot table coherent.
- **DD-015, 2026-12-09 (owner directive: pack each FPAA to full capacity).** The measurement constraint of DD-010 is per measured output, not per chip: a chip has one output per IO5 pin its primary routes a comparator to (two with `two_slot_primary`, Hardware 9 Dec). Measurable CABs carry their pin (`CabSpec.pin`, `FPAA_GATEWAY_CABS` flags `io5p`/`io5n`, preset `two-slot`); lease packing, gateway validation and the orchestrator's slot table allow one measured instance per (chip, pin). `FpaaBoard::measure` takes the slot; `pika serve` resolves the CAB to its routed pin and names the pin in the reply, and the gateway refuses a reply that does not confirm a configured pin. Compatibility: no pin means IO5P, a measure body's `cab` is optional and remotes send it only to gateways that list pins.

## Outcomes & Retrospective

Status at 2026-12-05 14:40Z: milestones 1–5 and 8 complete and tested without hardware (65 unit, 15 distributed and 3 simulate tests in the crate; 4 `fpaa_link` tests in the main crate; clippy clean). Remaining: the real-hardware smoke test on crowpi2, per-board addressing for stacked HATs (research), intra-node sharing, mTLS, and the hub-side packing rule and recommendations (another agent).
