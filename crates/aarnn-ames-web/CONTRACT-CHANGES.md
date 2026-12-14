# ames-web: contract notes and deviations

The service implements contract v1, the v1.1 additions (distributed FPAA) and
the v1.2 additions (exploit each FPAA fully before scaling).
No endpoint or metric name was changed. This file lists every place where the
implementation had to interpret the contract, tightened it or added to it, so
the infrastructure integration and the fpaa-gateway/node agents can rely on
the exact behaviour.

## Interpretations

1. **Demand body "brain/network id".** The field is `network_id`. `brain_id`,
   `brain` and `network` are accepted as aliases. It is optional and must match
   the id pattern.
2. **Demand body: hardware-served instances per kernel.** v1.1 asks for
   `migration` (hardware against software share per kernel), but the demand
   body only has `layers_fpaa_served`. The optional extension field
   `kernels_served: {kernel: count}` is accepted. When a node omits it, its
   `layers_fpaa_served` is counted as `fpaa_rhythm` instances, because the FPAA
   rhythm is the only kernel with hardware today. Without node reports, the
   newest decision log's layers on `fpaa_rhythm` and `software_rhythm` give
   the rhythm's share (`source: "decision_log"`).
3. **`where` for recommendations that are not about a host:**

   | Kind | `where` |
   |---|---|
   | `add_fpaa_board` | The host. It is `unknown` when only decision logs (no node reports) show unmet demand. |
   | `pack_or_share` (v1.2) | The boards with spare capacity or shareable circuits, comma-separated (`decision-log` for the fallback). |
   | `dedicated_pcb` | The hosts of live nodes that use or want the circuit's kernel, comma-separated, or `unplaced`. |
   | `decode_or_build_kernel` | The kernel id. The hosts that want it are in `evidence.hosts`. |
   | `alternative_circuit` | The context key (`kind/bandN/sizeN`). |

   `ames_fpaa_recommendation{kind,where}` is emitted once for each distinct pair.
4. **Labelled metrics without a fleet.** When no board has sent a heartbeat,
   the slot metrics come from the newest decision log, with
   `board="decision-log",host="unknown"`. `ames_fpaa_slots_total` is then
   `AMES_FPAA_SLOTS` (default 4: the Pi.Ka has four AN231E04 chips with one
   oscillator CAB each). When no node has reported demand,
   `ames_fpaa_demand_unmet` has one series per decision log, with
   `node="decision-log:<name>",host="unknown"`. Unlabelled series are never
   emitted, so `sum()` does not double-count.
5. **Board liveness.** A board or node is live while
   `now - last_report <= 3 × interval_s`. Slot totals count live boards only.
   `ames_fpaa_board_up` is 1 only when the board is live and reports
   `healthy`.
6. **`ames_fpaa_board_errors_total`** sums three things: `fallback` events in
   decision logs, `board` events whose reason is not "usable", and heartbeats
   that reported `healthy: false` or `needs_heal: true`.
7. **PCB candidate ("stable improvement").** A PCB candidate is a hardware
   record that meets all of these:
   - it is the newest record for its substrate and context, so it was not
     superseded;
   - its reward beats `previous_best`, or the baseline when there is no
     previous best, by at least the record's `margin`;
   - its `spice_check` is ok.
8. **Alternative circuit.** An alternative circuit is a record whose reward
   beats the newest record in the same substrate and context by more than the
   margin.
9. **Write latency in the comparison.** Records carry no per-circuit write
   time. `fpaa.write_us` is the catalogue's measured capacitor-only update
   (70 µs; 53 to 107 µs measured on crowpi2), and `write_us_source` says so.
10. **Software reward in the comparison.** When the decision log that logged
    the circuit has software-rhythm windows on the same layer, the software
    reward is their mean. Otherwise it is the record's undriven baseline.
    `software.reward_source` says which one was used.

## v1.2 (packing before scaling)

11. **Circuits on a board.** The heartbeat field is `circuits`:
    `[{chip, cab, kernel, consumers, shared, circuit?}]`, as in the
    contract.
    - `consumers` is a count or a list of node ids.
    - The optional `circuit` (alias `circuit_id`) names the circuit.
    - A top-level `consumers` field, the coordinator's wording, is also
      accepted. It is either an array shaped like `circuits`, or a map from
      circuit to a count or node list, and it is folded into `circuits`. A
      map key of the form `chip<N>-cab<N>-<kernel>` also gives the chip, CAB
      and kernel.
    - The hub cannot see a circuit's parameters, so a demand counts as able
      to share an existing circuit when the circuit runs a kernel the node
      wants. The gateway decides whether sharing actually works.
12. **Circuit label in `ames_fpaa_circuit_consumers{board,circuit}`.** It is
    the circuit id when given, else `chip<N>-cab<N>-<kernel>`.
13. **Packing efficiency of a board** comes from the first source available:
    the reported `packing_efficiency`, else `resources_in_use.cabs /
    resources_total.cabs`, else `slots_in_use / slots_total`. The source is
    reported as `efficiency_source`. A host's efficiency is the mean over its
    live boards, weighted by their CABs (or slots). It appears in
    `by_host[].packing_efficiency`. The metric is per board, with the `host`
    label for aggregation.
14. **Reachable boards** for a node are the live, healthy boards within
    `AMES_FPAA_RTT_THRESHOLD_MS` (5 ms) by the node's reported RTT. A board on
    the node's own host also counts when the node reports no RTT to it.
15. **Assessment window.** Unmet demand counts as sustained when a node has
    reported `layers_wanting_fpaa_unserved > 0` continuously for
    `AMES_FPAA_UNMET_WINDOW_S` (120 s). The per-node `unmet_for_s` shows how
    long it has been.
16. **Recommendation rule.** For each host whose nodes have unmet demand:
    - It recommends `pack_or_share` when any reachable board is below
      `AMES_FPAA_PACK_THRESHOLD` (0.85) or runs a circuit of a kernel the
      node wants. This is not a purchase. The evidence lists the free
      capacity and the shareable circuits.
    - Otherwise every reachable board is packed, or none is reachable. It
      then recommends `add_fpaa_board` at the host, but only once the demand
      is sustained.

    Only demand that hardware could serve counts. A node whose wanted
    kernels all lack a hardware implementation drives
    `decode_or_build_kernel`, not boards. A node that names no kernels
    counts.

    This supersedes v1.1's rule that a far nearest board alone triggers
    `add_fpaa_board`. A far board is now simply not reachable, and a node
    whose demand is served does not trigger a purchase.
17. **Time-division multiplexing** is a gateway mode. The hub ignores unknown
    heartbeat fields, so a gateway can report it later without breaking
    anything.

## Tightened

- **Ids and names** must match `^[A-Za-z0-9._-]{1,128}$` and must also not
  start with a dot, so `.`, `..` and hidden files cannot be addressed.
- **Netlists are never run verbatim.** Ingest and waveforms accept only
  element lines and a short allow-list of dot commands (`.model`, `.ic`,
  `.param`, `.subckt` and similar). They refuse the following:
  - `.control` and `.endc`;
  - `.include` and `.lib`;
  - `.exec`;
  - XSPICE `A` devices;
  - quotes, backticks and file references.

  The analysis is always the service's own.
- **Cookie-authenticated POSTs** must carry an `Origin` that matches
  `AMES_PUBLIC_BASE_URL`; this is Gail's same-origin rule. Bearer tokens (the
  orchestrators, gateways and nodes) are not affected.
- **Body caps:**
  - circuit ingest: 1 MiB (`AMES_MAX_BODY_BYTES`);
  - heartbeats and demand reports: 512 KiB;
  - a heartbeat: at most 4096 leases, 64 kernels and 1024 circuits, with
    resource maps of at most 16 keys and `resources_in_use` no higher than
    `resources_total`;
  - a demand report: at most 64 kernels and 256 RTT entries;
  - the registry: at most 1024 boards and 4096 nodes, beyond which the
    response is 429 `registry_full`. Entries silent for 7 days are pruned.

## Additions (backwards compatible)

- **New endpoint:** `GET /api/ames/v1/comparisons` returns the same-seed arm
  comparisons across all experiments.
- **SSE events:** besides `circuit`, `experiment` and `job`, the stream sends
  the following:
  - `hello` on connect;
  - `fleet` on each heartbeat or demand report;
  - `lagged` when a slow client missed events.
- **`POST /fpaa/demand`** answers `{ok, node_id, boards_with_free_slots:[...]}`.
  The list holds the live, healthy boards with free slots, nearest first by
  the node's reported RTT, so a node can pick a gateway.
- **`GET /fpaa/boards`** returns
  `{generated_unix_s, live, stale, boards:[...]}`. Each board carries:
  - `live` and `status` (`live`/`stale`);
  - `age_s`;
  - the lease list, with an `expired` flag on each lease;
  - the heartbeat counters.
- **`GET /circuits/{id}/bom`** returns an object:
  - `lines`, each with `reference`, `value`, `part`, `footprint` and `qty`,
    plus the references array and prices;
  - `total_gbp`;
  - `price_basis`;
  - `price_table`.
- **Layout JSON** adds:
  - `rules`;
  - `notes`;
  - per component: `kicad_footprint`, `part`, `body`, `courtyard` and
    `implements`;
  - per pad: `function`, `shape` and `drill`;
  - more `stats` fields.

  Pad `layer` is `top` (SMD) or `both` (plated through-hole). Track `layer`
  is `top` or `bottom`.
- **The 202 pending body** also has `job`, `circuit` and `retry_after_ms`, and
  the response sets `Retry-After`.
- **Waveforms** add the following:
  - `substrate`;
  - `periods` and `settle_periods`;
  - `t_offset_s`;
  - `freq_trace`;
  - `freq_error_vs_measured_pct` and `freq_error_vs_predicted_pct`;
  - `expected`;
  - `representation`, the statement that these are SPICE waveforms of the
    PCB equivalent and not a capture from the chip.
- **Extra metrics:**
  - `ames_web_job_seconds_sum` and `ames_web_job_seconds_count` (the
    histogram's standard companions);
  - `ames_web_job_failures_total{kind}`;
  - `ames_web_ready`;
  - `ames_web_records{kind}`;
  - `ames_web_scan_errors_total`;
  - `ames_web_pool_workers`.
- **Auth cache.** A successful Customers validation is cached for 10 s
  (`AMES_AUTH_CACHE_S`), keyed by a SHA-256 of the credential. Denials are not
  cached. Customers' `can_use` flag is read for the `use` level; Gail reads
  only `can_observe` and `can_control` because its dashboard has no `use`
  level.
- **Interwoven merging.** `GET /api/ames/v1/discovery/interweave` (observe)
  publishes the interweave pass of the discovery loop: its decisions,
  selection physics, verification and benefit numbers. A circuit record may
  carry an optional `interwoven` section (schema `ames.interwoven/1`). Ingest
  validates it: at least two members, a passive selector for each, and a
  passing verification. A record with `aarnn.kernel = "interwoven"` must
  carry the section. Records without it are unchanged: their PCB layout,
  SVG, BOM and KiCad netlist are byte for byte as before (the 2xN header
  with `IN` and the `header_2xn` price row appear only on records with the
  section). New metrics:
  - `ames_interweave_passes_total`;
  - `ames_interweave_last_pass_unix_s`;
  - `ames_interweave_in_flight`;
  - `ames_interweave_memberships{verdict}`;
  - `ames_interweave_merged_total`;
  - `ames_interweave_candidates`;
  - `ames_interweave_groups`.

  See section 6a of `docs/ames/autonomous-discovery.md`.
