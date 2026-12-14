# aarnn-ames-web (`ames-web`)

`ames-web` is the AMES web service and GUI for the FPAA circuits that AARNN networks keep, and the hub for distributed FPAA use. It reads the circuit provenance records that `aarnn-fpaa-orchestrator` writes (`CircuitRecord`, schema 1) and serves the following:

- the record, its SPICE netlist and connections;
- the AARNN kernel portion and runner interface, with the evidence;
- oscilloscope-style ngspice waveforms of the circuit's continuous-time PCB equivalent;
- a placed and autorouted two-layer PCB (SVG, layout JSON, KiCad netlist, BOM);
- an honest FPAA-versus-software comparison;
- the orchestrator experiments;
- the FPAA board registry and node demand (contract v1.1), with the capacity summary and Prometheus metrics that the estate recommender reads.

The contract lives with the infrastructure integration. This crate implements v1, v1.1 and v1.2 (exploit each FPAA fully before scaling), and `CONTRACT-CHANGES.md` lists every interpretation and addition.

## Run

```bash
# Local development (no auth, loopback only):
AMES_AUTH_MODE=off \
AMES_RESULTS_DIR=/path/to/orchestrator-results \
cargo run -p aarnn-ames-web --bin ames-web
# open http://127.0.0.1:8096/

# Behind Refiner:
AMES_WEB_LISTEN=0.0.0.0:8096 \
AMES_BASE_PATH=/ames \
AMES_CUSTOMERS_API_BASE=http://customers.customers.svc.cluster.local:5010 \
AMES_PUBLIC_BASE_URL=https://api.neuralmimicry.ai \
ames-web
```

The crate is a workspace member but not a default member, so use `-p aarnn-ames-web`. The following commands test and check it:

- `cargo test --locked -p aarnn-ames-web`
- `cargo clippy -p aarnn-ames-web --all-targets -- -D warnings`

The SPICE waveform tests skip when `ngspice` is not installed.

The service shuts down gracefully on SIGTERM or Ctrl-C:

- event streams end;
- running ngspice children are killed;
- the fleet registry snapshot is written.

## Environment

These variables come from the contract:

| Variable | Default | Meaning |
|---|---|---|
| `AMES_WEB_LISTEN` | `127.0.0.1:8096` | Listen address |
| `AMES_CIRCUIT_DIR` | `AARNN_FPAA_CIRCUIT_DIR`, else `$XDG_STATE_HOME/aarnn/fpaa-circuits`, else `~/.local/state/aarnn/fpaa-circuits` | Circuit records (`<id>.json`, `<id>.cir`, `index.jsonl`) |
| `AMES_RESULTS_DIR` | unset | Experiment JSONs (`fpaa_orchestrator_loop --json`, `fpaa-orchestrator simulate --json`) and decision logs (`*.jsonl`) |
| `AMES_SPICE` | `ngspice` | SPICE binary; `off` disables waveforms (503 `spice_disabled`) |
| `AMES_AUTH_MODE` | `service_access` | `off` is refused unless the listen address is loopback |
| `AMES_CUSTOMERS_API_BASE` | unset | Customers base URL; the service checks `<base>/api/session`. While it is unset, API requests fail closed (503) |
| `AMES_BASE_PATH` | `/` | `/ames` behind Refiner. Routes are served both at the root and under the base path, so it works whether or not the proxy strips the prefix |

These variables tune the service:

| Variable | Default | Meaning |
|---|---|---|
| `AMES_DECISION_LOGS` | unset | Extra decision log files, comma-separated |
| `AMES_STATE_DIR` | `$XDG_STATE_HOME/aarnn/ames-web`, else `~/.local/state/aarnn/ames-web` | Where the fleet registry snapshot `fleet.json` is written (atomically, every 10 s when changed, and at shutdown). `off` keeps it in memory only |
| `AMES_WEB_WORKERS` | half the cores | CPU job pool (ngspice runs, autorouting) |
| `AMES_SPICE_TIMEOUT_S` | 60 | ngspice is killed after this |
| `AMES_REQUEST_TIMEOUT_S` | 30 | Per-request timeout (not for the event stream) |
| `AMES_MAX_BODY_BYTES` | 1048576 | Circuit ingest cap (heartbeats and demand: 512 KiB) |
| `AMES_RESCAN_S` / `AMES_TAIL_S` | 30 / 2 | Full directory rescan, and the `index.jsonl` tail interval |
| `AMES_CUSTOMERS_SESSION_COOKIE` | `nm_customers_session_v2` | The only cookie forwarded to Customers |
| `AMES_CUSTOMERS_TIMEOUT_MS` | 3000 | Customers session check timeout |
| `AMES_CUSTOMERS_LOGIN_URL` | unset | Returned as `login_url` with 401 |
| `AMES_PUBLIC_BASE_URL` | unset | Origin required for cookie-authenticated POSTs (Gail's same-origin rule) |
| `AMES_AUTH_CACHE_S` | 10 | How long a successful validation is cached |
| `AMES_FPAA_SLOTS` | 4 | Slots assumed for a board known only from a decision log |
| `AMES_FPAA_RTT_THRESHOLD_MS` | 5 | Boards further than this from a node do not count as reachable for it |
| `AMES_FPAA_PACK_THRESHOLD` | 0.85 | Packing efficiency at which a board counts as fully exploited |
| `AMES_FPAA_UNMET_WINDOW_S` | 120 | How long unmet demand must persist before a board is recommended |
| `AMES_USEFULNESS_WEIGHTS` | `possible=0.3,effective=0.3,practical=0.15,efficient=0.15,cost=0.1` | Usefulness weights (PROPOSED): the circuit table order and the pruning order |
| `AMES_STORAGE_INTERVAL_S` / `AMES_STORAGE_PRUNE` | 300 / `on` | Storage pass period; `on`, `dry_run` or `off` |
| `AMES_STORAGE_TIGHT_FREE_PCT` / `AMES_STORAGE_TARGET_FREE_PCT` | 10 / 15 | Tight below this free percentage on the store or discovery filesystem; prune until the target (hysteresis) |
| `AMES_STORAGE_QUOTA_BYTES` / `AMES_STORAGE_QUOTA_TARGET_PCT` | unset / 90 | Optional quota on the bytes AMES owns (`20G`); prune to this share of it |
| `AMES_STORAGE_KEEP_PER_KERNEL` / `AMES_STORAGE_KEEP_PER_TYPE` | 5 / 2 | Most useful circuits never pruned per kernel and per circuit type |
| `AMES_STORAGE_MAX_ACTIONS` / `AMES_STORAGE_GRACE_S` | 1000 / 3600 | Deletions per pass; files newer than this are never pruned. Policy and protections: [docs/ames/hub-retention-and-ranking.md](../../docs/ames/hub-retention-and-ranking.md) |
| `AMES_DISCOVERY` | `off` | Autonomous discovery: `off`, `plan` (prioritise, queue, rank, publish; submit nothing) or `run`. All `AMES_DISCOVERY_*`, `AMES_GAIL_*` and `AMES_CONDUCTOR_*` settings are in [docs/ames/autonomous-discovery.md](../../docs/ames/autonomous-discovery.md) |

## Auth

The service uses the shared `service_access` contract the way Gail does:

1. It forwards the caller's bearer token, or the one configured session cookie, to Customers' `/api/session`. The request follows no redirects, has a timeout and reads a bounded body.
2. It requires `authenticated` and a valid user.
3. It requires an explicit `service_access.ames` entry:
   - `can_observe` for GET;
   - `can_use` for POST (circuit ingest, heartbeats, demand).

Service-account tokens work with their explicit grants only, and get no human fallback. The following endpoints are public:

- `/healthz`, `/readyz` and `/metrics`;
- the UI shell and its assets, which contain no data.

## Endpoints

All `/api/ames/v1/*` routes need auth. Errors are JSON, `{"error": code, "message": text}`, with proper status codes.

Only working circuits leave AMES: the paths consumers use return or accept only circuits working for the use asked (`use=functional` by default), and refuse others with 409 `not_working` and the `reasons`. `include=all` lists everything for the AMES-internal views (the GUI, research). Fabrication paths (`pcb*`, `bom`) need the hardware form of the use. See [docs/ames/hub-retention-and-ranking.md](../../docs/ames/hub-retention-and-ranking.md).

| Method and path | Access | Returns |
|---|---|---|
| `GET /healthz` | public | `{"ok":true}` |
| `GET /readyz` | public | 200 once the circuit directory has been scanned, else 503 |
| `GET /metrics` | public | Prometheus text |
| `GET /circuits?substrate=&layer=&limit=&sort=&kernel=&type=&include=&use=` | observe | Summaries of working records, ordered by usefulness (PROPOSED) across kernels and circuit types; `sort=global\|newest`; `include=all` for every record |
| `GET /circuits/{id}` | observe | The full `CircuitRecord` (409 `not_working` unless working, or `include=all`) |
| `GET /circuits/{id}/netlist` | observe | `.cir` text |
| `GET /circuits/{id}/waveforms?periods=N` | observe | 202 `{"status":"pending"}` until ready, then traces V1 to V3, `freq_hz` and `vpp` |
| `GET /circuits/{id}/pcb` | observe | 202 until ready, then the layout JSON |
| `GET /circuits/{id}/pcb.svg` | observe | 202 until ready, then the SVG |
| `GET /circuits/{id}/pcb.kicad.net` | observe | KiCad netlist (export version E) |
| `GET /circuits/{id}/bom` | observe | Bill of materials with an indicative GBP cost |
| `GET /circuits/{id}/comparison` | observe | FPAA against software |
| `GET /comparisons` | observe | Same-seed arm comparisons |
| `GET /experiments` | observe | Loop arms, simulate reports and decision logs |
| `GET /experiments/{name}` | observe | One of them |
| `GET /capacity` | observe | Slots, unmet demand, unavailable kernels, PCB candidates, alternatives, BOM costs, `by_host`, `by_node`, `migration`, `recommendations` |
| `GET /discovery` | observe | Discovery loop: mode, gates, priorities with reasons, queue, running, decisions, promotions, hardware windows waiting for approval, adviser notes |
| `GET /discovery/fronts` | observe | Ranked working candidates (Pareto fronts, functional-first, verdicts apart) per kernel, context and device; `include=all` for every candidate |
| `GET /discovery/best?use=` | observe | Best-known working design per kernel and context (simulated) and best working measured rhythm circuit per context, with the counts and evidence nodes recheck: what orchestrators pull |
| `GET /usefulness?include=&use=&sort=&kernel=&type=&kind=&limit=` | observe | The circuit table: every record and kernel design with usefulness (PROPOSED), `working_for`, circuit type and rank, interleaved across kernels and types |
| `GET /storage` | observe | Storage accounting, pressure, protections and the pruning audit |
| `GET /discovery/calibration` | observe | Measured over predicted per board, chip and CAB clock from hardware records, with drift per day |
| `GET /discovery/registry` | observe | The kernel registry the loop plans from |
| `GET /discovery/interweave` | observe | Interwoven merging: last pass (candidates, exclusions, groups), evaluations with selection physics, ngspice verification and benefit numbers, combined records |
| `POST /discovery/approvals/{id}` | control | `{"decision": "approve"\|"reject", "note"}` for a waiting hardware window; refused with auth off. Records the decision only |
| `GET /events` | observe | SSE: `hello`, `circuit`, `experiment`, `job`, `fleet`, `discovery`, `storage` |
| `GET /fpaa/boards` | observe | The registry, with liveness and leases |
| `POST /circuits` | use | Ingest a record: validated, stored atomically; identical content is idempotent |
| `POST /fpaa/boards/heartbeat` | use | Gateway heartbeat |
| `POST /fpaa/demand` | use | Node demand; the answer lists live boards with free slots, nearest first |
| `GET /` (under `AMES_BASE_PATH`) | public | The UI |

### Metrics

FPAA capacity and recommendations:

- `ames_fpaa_slots_total{board,host}`
- `ames_fpaa_slots_in_use{board,host}`
- `ames_fpaa_board_up{board,host}`
- `ames_fpaa_packing_efficiency{board,host}`
- `ames_fpaa_circuit_consumers{board,circuit}`
- `ames_fpaa_demand_unmet{node,host}`
- `ames_fpaa_rtt_ms{node,board}`
- `ames_fpaa_kernel_demand{kernel,host}`
- `ames_hw_migration_share{kernel}`
- `ames_fpaa_recommendation{kind,where}`
- `ames_fpaa_kernels_unavailable{kernel}`
- `ames_fpaa_board_errors_total`
- `ames_fpaa_circuits_total{substrate}`
- `ames_fpaa_pcb_candidates`
- `ames_fpaa_alternative_circuits`
- `ames_fpaa_pcb_bom_cost_gbp{circuit}`

Storage and usefulness (additive): `ames_storage_bytes{area,kind,category,kernel}`, `ames_storage_files{...}`, `ames_storage_category_bytes{category}`, `ames_storage_owned_bytes`, `ames_storage_quota_bytes`, `ames_storage_fs_size_bytes{area}`, `ames_storage_fs_avail_bytes{area}`, `ames_storage_fs_free_ratio{area}`, `ames_storage_pressure_tight`, `ames_storage_pruning`, `ames_storage_protected{guard}`, `ames_storage_pruned_bytes_total{kind}`, `ames_storage_prune_actions_total{action}`, `ames_storage_last_pass_unix_s`, `ames_circuit_usefulness_best{kernel,circuit_type,label="PROPOSED"}`, `ames_circuits_held{kernel}` and `ames_circuits_working{kernel,use}`.

Service internals:

- `ames_web_jobs_inflight{kind}`
- `ames_web_job_seconds_bucket{kind,le}`, with `_sum` and `_count`
- the extras listed in `CONTRACT-CHANGES.md`

## How it works

**Non-blocking.**

- File scans run on blocking workers, and so do ngspice and the autorouter.
- CPU jobs run on a bounded pool: a semaphore sized by `AMES_WEB_WORKERS` around `spawn_blocking`.
- Results are cached by the record's content hash (SHA-256 of its canonical JSON).
- Concurrent identical requests share one job.
- A request never waits for a job.

**Incremental index.**

- `index.jsonl` is tailed every 2 s.
- A full rescan every 30 s notices changed and removed files.
- New records, experiments, job transitions and fleet reports are pushed over SSE.

**Waveforms.**

- The record's netlist is never run as is. The service keeps element lines and an allow-list of dot commands, and refuses `.control`, `.include`, `.lib`, `A` devices and file references.
- It then appends its own transient: 20 settling periods, then N periods, sampled at period/400, written with `wrdata`.
- ngspice runs in a fresh private directory with `HOME` pointing at it, and is killed on timeout or shutdown.
- `freq_hz` comes from rising mean crossings, and `vpp` from the full-resolution trace.
- The traces are resampled to 2000 points.
- These are SPICE waveforms of the PCB equivalent, not captures from the chip. The chip is only measured as a frequency.

**PCB.**

- Footprints:
  - 0805 for R and C;
  - SOD-123 for the diodes;
  - one SOIC-14 quad op-amp for the op-amp sections, with the spare section wired as a grounded follower;
  - a SOIC-8 single op-amp (TL071/OPA171 pinout) for an op-amp without a section letter, such as the low-pass equivalent's `U1`;
  - a 2x3 header for VCC, VEE, GND and the outputs. A driven circuit also brings out its stimulus input there: the net its netlist drives from a source, labelled `IN (filter input)` on the low pass.
- Placement is deterministic and grouped by net connectivity. It is tried on a compact outline first.
- The router is a deterministic two-layer A* maze router on a 0.25 mm grid:
  - Manhattan moves, with a preferred direction per layer;
  - vias of 0.6 mm diameter with a 0.3 mm drill;
  - 0.25 mm tracks and 0.2 mm clearance, checked exactly against capsules, rectangles and disks;
  - multi-pin nets grown as trees;
  - rip-up and reorder passes.
- An exact DRC follows. It checks shorts, clearance, edge clearance, and the connectivity of every net reported as routed. Unrouted nets are listed, never hidden.

**Capacity.**

- Live board heartbeats and node demand reports come first. Without them, the service falls back to the newest decision log and `AMES_FPAA_SLOTS`.
- Each FPAA is exploited fully before scaling (v1.2). Heartbeats may report resources, the circuits on each CAB with their consumers, the packing efficiency and the shared leases.
- It recommends where to act:
  - `pack_or_share` (not a purchase) when nodes have unmet demand but a reachable board has spare capacity, or runs a circuit of a kernel they want;
  - `add_fpaa_board` at a host only when every board its nodes can reach is packed above `AMES_FPAA_PACK_THRESHOLD`, or none is reachable, and the unmet demand has lasted `AMES_FPAA_UNMET_WINDOW_S`;
  - `dedicated_pcb` for hardware circuits with a stable improvement, near the nodes that use them;
  - `decode_or_build_kernel` when nodes want a kernel that has no hardware;
  - `alternative_circuit`.
- The BOM costs use a small, labelled price table (indicative GBP list prices, not a quote).

## Views

The UI is a single page embedded in the binary: vanilla JavaScript, no CDN, a strict Content-Security-Policy. It uses the NeuralMimicry look (the Conductor header, palette, cards and icon). It works under `AMES_BASE_PATH`. Tabs and controls support the keyboard, and status regions are announced.

- **Circuits.** Every circuit permutation (provenance records and kernel designs) ordered by usefulness (PROPOSED) across kernels and circuit types, with filters (order, kernel, type, kind, working, substrate, search). Each row has its substrate badge, the uses it is working for (or why not) and whether it was promoted or pruned.
- **Storage.** Pressure, filesystems, bytes by category, kind and kernel, protections and the pruning audit.
- **Circuit detail.** The substrate shows prominently, with a notice on simulated records, and the consumer gate for each use (with a notice when consumers never receive the circuit). Tabs:
  - **Overview:** description, the AARNN kernel portion, the runner interface, evidence, the FPAA reproduction bytes and the SPICE check.
  - **SPICE:** the netlist (copy and download), the components table and the connections table.
  - **Oscilloscope:**
    - a dark scope grid with V1, V2 and V3 traces;
    - time/div, V/div, position and window (periods);
    - trace toggles;
    - two cursors, moved with a click or drag, or with the arrow keys;
    - readouts for Δt, 1/Δt and the values at the cursors, against the chip's measured frequency.
  - **PCB:**
    - the SVG with pan (drag or arrow keys) and zoom (wheel, +/- or 0 to fit);
    - layer toggles (top and bottom copper, pads, vias, silkscreen, ratsnest, outline);
    - routing stats, DRC and unrouted nets;
    - downloads (SVG, KiCad netlist, layout JSON);
    - the BOM with its cost estimate and price table.
  - **FPAA vs software:**
    - frequency, uncertainty, write latency, reward and CPU per tick, with their deltas;
    - honest observations;
    - verdicts (functional; biological fidelity not established);
    - the same-seed arm comparisons, with per-layer health and fitness.
- **Experiments.** All loop arms, simulate reports and decision logs, the same-seed comparisons, and a detail page for each one.
- **Fleet.**
  - boards, with live or stale status, slot use, packing efficiency, resources, health, kernels and heartbeat age;
  - what runs on each board: chip and CAB, kernel, circuit, consumers, shared or exclusive;
  - leases;
  - nodes, with how long their demand has been unmet;
  - the node-to-board RTT matrix;
  - migration progress per kernel;
  - recommendations.
- **Capacity.**
  - slot, demand, kernel, error, PCB-candidate and alternative counts;
  - recommendations with what to do and where;
  - the per-host table;
  - PCB candidates, alternatives and kernels without hardware;
  - migration;
  - BOM cost per circuit.
