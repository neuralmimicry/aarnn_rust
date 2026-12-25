# Agentic experiments: typed experiment spec, MCP server, skills and plain-English experiment chat

This ExecPlan is a living document maintained under `.agent/PLANS.md`. Keep `Progress`, `Surprises & Discoveries`, `Decision Log` and `Outcomes & Retrospective` current as work proceeds.

## 1. Purpose and observable outcome

Owner directive, 17 Dec 2026 (verbatim):

> "ensure aarnn_rust always remains non-blocking, exploits parallelism/multicores, distributed computing to the fullest, all using industry best practices and remains fully able to be manipulated via AI/MCP/Agentic/Skills with an easy chat interface for customers to write in plain english the experiment they wish to perform in the aarnn infrastructure"

When this plan is complete:

1. A customer types an experiment in plain English ("drive the fly's sugar neurons at 50 and 150 Hz and see if MN9 fires") in the web UI or the desktop UI.
2. An LLM reached through Gail (`/v1/chat/completions`, model `gail-auto`) turns it into a **typed experiment spec** by calling the same tools an MCP client calls. The spec is validated against its JSON Schema; the model never executes free text.
3. The draft appears as an editable form generated from the schema's UI hints, with a resource and credit estimate. Nothing runs until the human presses **Confirm**; the confirm binds the exact estimate digest.
4. The experiment runs asynchronously on the customer's own isolated network copies on the shared engine: every scan point is one run, runs are scheduled over the runtime's bounded worker pool across cores, long runs yield between chunks, and nothing blocks the UI, the async runtime, other tenants' networks, the shared brain or Gail's mirror.
5. Progress streams back; results arrive as typed artefacts (spikes, traces, statistics, provenance), plotted, with a deterministic plain-English summary.
6. The same tool set is an MCP server (`rmcp`): stdio for local Claude Code and Streamable HTTP behind the web UI's auth (internal only). Claude Code skills in `.claude/skills/` teach an agent the safe workflow.

The experiment model follows the structure of OBI's "scan configs" (blocks of typed elements, any parameter may be a list to make a grid or coupled scan), natively for AARNN: AARNN networks, AARNN neuron populations and topology classes, AARNN dynamics at a chosen depth, embodiment in Webots/MuJoCo. aarnn_rust never calls OBI; the OBI survey (`~/.cache/obi-data/obi-survey-20261217/`) is a specification only.

## 2. Specification authority and traceability

- Estate plan: `conductor/docs/execplans/estate-mcp-agentic-interfaces.md` (approved by the owner on 11 Dec 2026, decisions D-001..D-013). This plan is the aarnn_rust slice of its M1 (read-only MCP), M4 item 2 (own-sandbox use tools) and the customer-facing chat. It follows that plan's tool conventions (section 6.2), authorisation (6.3), approval matrix and hard-deny list (6.5) and AARNN principles (section 8).
- `docs/specifications/distributed-whole-brain-emulator-v1.1.md` invariants honoured: brain-domain isolation (INV-006/INV-007 via per-run engines keyed by tenant), no autonomous fidelity change (INV-013/INV-014: the spec can keep or raise depth, never lower it), non-blocking control paths (bounded queues, no lock across `.await`).
- Phase plans read first: `phase-05-multi-brain-scheduler.md` (independent brain contexts, bounded fair dispatch; the `multi_brain_scheduler` flag stays off) and `phase-07-management-plane.md` (asynchronous `Operation`-style resources for long work, idempotency, server-side default-deny authorisation).
- Owner rules (memory): biomimicry, never simplification; growth stays on for every network; neuromodulators stay in transmission; GPU-aware where spare; bit-exact `libm` in kernels; non-blocking for all networks; Gail keeps priority and is never flooded; never downsize models; never take real payments; never deploy; nothing public before the M3 security review.

## 3. Prerequisites and phase boundary

- M0 hardening items that gate exposure (not code in this plan): G6 (`--auth-mode none` refused off loopback) and the Customers token TTL work. Until G6 lands, `/mcp` is mounted only when the web UI runs with an authenticating mode or on a loopback listener, and only when `--enable-mcp` is set.
- nmchain `agent_action` (nmchain #8, merged on origin/main) is the audit sink. Approval records in Conductor (`agent_approvals`, M2) do not exist yet; until they do, human approvals are HMAC-bound tokens issued by the web UI's own confirm surface for the signed-in human (see 6.4), and control tools fail closed when no approval key is configured.
- SONATA import (`aarnn_sonata`, branch `feat/sonata-import`, another agent) is consumed through an adapter trait. Until it merges, `network_import_sonata` reports "importer not available in this build".
- Schema-driven forms (`feat/obi-browser`, another agent) render the schema published here; the chat panel ships a minimal generic renderer so it works before that lands.

## 4. Scope and explicit non-goals

In scope:

- `crates/aarnn-experiment`: the typed spec (serde + `schemars` JSON Schema with OBI-compatible UI hints), validation with structured typed errors, scan expansion, a data-driven resource and credit estimate, the stimulus compiler (pure, deterministic, `libm`), typed artefacts and analyses, and the asynchronous run service (`submit`, `status`, `list`, `cancel`, `results`, `subscribe`).
- Root crate `src/experiment_engine.rs`: the executor that runs each scan point as an isolated engine instance under the runtime manager's existing bounded worker pool.
- `crates/aarnn-mcp`: tool registry (one code path for MCP and chat), policy (scope, risk, approval), approvals, nmchain audit with outbox, `rmcp` server handler, stdio binary, Streamable HTTP router, the chat agent loop and the Gail client.
- Web UI: `/api/experiments/*`, `/api/agentic/*`, `/mcp` (flagged), and the experiment chat panel. Desktop UI: `src/ui/experiment_chat.rs` and a small hook in `src/ui.rs`.
- Skills under `.claude/skills/` and an example gallery.

Non-goals (this plan):

- No public exposure; `mcp.neuralmimicry.ai` stays dark until M3 (D-005).
- No billing charge or payment: credits are estimated and metered for display only.
- No shared-brain control. Shared-brain tools are status (R0) and propose-only (R1, write-only proposal log, human approval).
- No new scheduler: runs use the runtime manager's semaphore and blocking pool; the distributed orchestrator path for very large networks is phase 3.
- No change to neuron/synapse equations or to growth/neuromodulation defaults.

## 5. Repository orientation

Verified on `origin/main` at `47c4fd3b` (0.1.73) on 17 Dec 2026.

- Workspace root `Cargo.toml`; members include `crates/*`. New members: `crates/aarnn-experiment`, `crates/aarnn-mcp`.
- `src/runtime.rs` `RuntimeManager`: per-owner runtime workspaces, a `Semaphore` of `local_worker_limit` permits, steps on `spawn_blocking`, the Continuum autoscaler fed by `RuntimeMetrics.demand_ratio`, cluster-run delegation (`runs_in_cluster`). This is the tenant-isolated engine the executor uses.
- `src/engine.rs` `RunnerEngine` (snapshot import/export, `step`, `activity` incl. neuromodulator sample); `src/runner.rs` `Runner` (public `v_h`, `v_o`, `syn_*`, weight matrices, `topo` under `growth3d` with per-node `region_name` / `type_name`).
- `src/tenancy.rs`: entitlements and quota decisions (fail closed). `src/service_access.rs`: `observe < use < control`.
- `src/nmchain.rs` `NmChainClient`: extended with `submit_agent_action` (nmchain `POST /api/events/agent_action`).
- `src/bin/web_ui.rs`: `build_app`, `api_access_requirement` (fails closed to `aarnn:control`), `api_auth_middleware` (session or bearer), `AppState`.
- Front end `web_ui/index.html`, `web_ui/app.js` (`runtimeFetch`). New: `web_ui/experiment-chat.js`.
- Desktop UI `src/ui.rs` (`App`, top bar selectable labels). New module `src/ui/experiment_chat.rs`.
- Gail client pattern: `crates/aarnn-ames-web/src/discovery/intel.rs` (status load check, degraded detection, trading-marker refusal).
- MCP: no crate in the workspace used MCP before this plan. `rmcp` 3.15.0 (official Rust SDK, Apache-2.0, dual-era 2026-07-28 / 2025-11-25) is the estate plan's choice (6.2).

## 6. Architecture and safety constraints

### 6.1 Shape

```
 web UI chat panel ──┐                          Claude Code (stdio)          internal agents (HTTP)
 desktop chat panel ─┤ /api/agentic/chat/*      aarnn-mcp --stdio            /mcp (flag, loopback unless auth)
                     ▼                                │ RemoteDispatch               │
            ChatManager (one turn/session,            ▼ /api/agentic/tools/{name}    ▼
            Gail cap, R0 tools only) ───────────► ToolRegistry ◄──────── rmcp ServerHandler (AarnnMcpServer)
                     │ Gail /v1/chat/completions   policy (scope, risk, approval, chat-callable),
                     │ gail-auto, OpenAI tools     approvals (HMAC, op-hash bound, single use),
                     ▼                             audit (nmchain agent_action; R1 outbox, R2+ fail closed)
                                                          │
                                       ExperimentService (aarnn-experiment): validate, expand, estimate,
                                       per-tenant and global admission, async runs, bounded artefacts
                                                          │ RunExecutor trait (PR-O job API shape)
                         ┌────────────────────────────────┼─────────────────────────────┐
                 MockExecutor (tests, --mock)    RunnerExecutor (src/experiment_engine.rs)   orchestrator executor (PR-N, next)
                                                 private Runner per run, spawn_blocking chunks
```

The registry is the single policy point: MCP over stdio forwards to the web
UI, so policy, approvals and audit are server-side for every channel. The
executor is behind `RunExecutor` so placement can move to the orchestrator
(audit PR-N) without changing the job API (audit PR-O); nothing here calls
the management API or the runtime scheduler (audit F06, F07).

### 6.2 Experiment spec (schema version 1)

Blocks mirror OBI's scan config, native to AARNN. The authoritative list is
`crates/aarnn-experiment/tests/snapshots/experiment-schema.json`.

| Block | Kind | Elements |
|---|---|---|
| `info` | single | title, description, hypothesis, tags |
| `scan_type` | single | `grid` (Cartesian product) or `coupled` (zip; equal lengths) |
| `initialise` | single | network (`workspace` / `template` with `variant` / `imported`), duration, development (growth) period, seed, `v_init`, `dt` (bounded), fidelity (`aarnn_depth` kept or raised; numerical profile `reference` or `gpu_where_certified`), membrane capacitance, initial neuromodulator levels |
| `neuron_sets` | dictionary | `all`, `population` (+ layer), `ids`, `property` (cell type, region, modality), `topology_class` (multipolar, unipolar, pseudo-unipolar, bipolar, anaxonal), `predefined` (imported node sets), `combined` (union/intersection/difference); sampling percentage and seed |
| `timestamps` | dictionary | `single`, `regular`, `explicit` |
| `distributions` | dictionary | constant, uniform, normal, log-normal, gamma, exponential |
| `stimuli` | dictionary | absolute current clamp (constant, linear, pulse train, sinusoid, noise/OU), relative current clamp (% of rheobase: constant, linear, noise), spike inputs (Poisson, sinusoidal Poisson, regular, synchronous, replay), sensory modality drive, neuromodulator pulse |
| `recordings` | dictionary | spikes, voltage, synaptic current (all/AMPA/NMDA/GABA), neuromodulators, population rate, robot telemetry |
| `synaptic_manipulations` | dictionary | scale weights, disconnect, receptor block |
| `neuronal_manipulations` | dictionary | silence, threshold offset |
| `embodiment` | optional single | engine (`webots`, `mujoco`, `unreal`, `unity`, `isaac`, `real_hexapod`), body (registry profile or alias), world, duration, mode (`closed_loop`, `stand`, `observe_only`), start pose (scannable), real-time factor, behavioural metrics (distance, displacement, speed, gait regularity, falls, food found, get-up success, chemotaxis index, collisions, energy) |
| `analyses` | dictionary | firing rates, ISI statistics, PSTH, scan curve (IV, F-I), response comparison, neuromodulator summary |

Every numeric field carries units, limits and OBI-compatible UI hints (`ui_element`, `units`, `group`, `group_order`, `parameter_order_priority`, `reference_types`), so the schema-driven forms on `feat/obi-browser`, the chat and validation render one spec (`aarnn://experiment/schema`, `aarnn://experiment/form-layout`). Any field typed as a scan may be a list. All structs deny unknown fields, which also rejects prompt-injected keys such as `growth_enabled: false`.

`real_hexapod` is risk class R5: the validator limits it to 600 s, 8 runs and real time, the service refuses it without a physical approval, and the tool needs a human approval token for that exact submission. The robot bridge (`feat/freenove-hexapod-bridge`) adds its own arm/disarm and e-stop; this work builds no robot control.

Current clamp enters the membrane by operator splitting: before each step, `dV[mV] = 1000 · I[nA] · dt[ms] / C_m[pF]`, default C_m 100 pF (Izhikevich 2007). Relative clamps use the cell's Izhikevich rheobase `((5 − b)² / 0.16 − 140) · C_m / 1000` nA. Spike inputs into sensory cells use the sensory path; into hidden or output cells they depolarise the cell past threshold for that step so the spike travels the network's own synapses, delays and neuromodulated transmission.

### 6.3 Execution, non-blocking and distribution

- `submit` validates, expands, estimates, checks the confirmation digest and idempotency key, admits against per-tenant (active experiments, concurrent runs) and global bounds, records the experiment and returns at once (`TooBusy` instead of queueing without bound). A supervisor task per experiment starts runs under a tenant permit then a global permit, with a wall-time timeout from the estimate; nothing waits on a run inside a request.
- `RunnerExecutor` builds a private `Runner` per run from the template (single cell with the Izhikevich class, cortical column defaults, or the body profile's generated network config), seeded from the spec, with growth and neuromodulation as configured. It runs on `spawn_blocking` in chunks (`NM_EXPERIMENT_CHUNK_STEPS`), checking cancellation and the CPU quota between chunks. Each step uses the runner's own Rayon parallelism; scan points run concurrently up to `NM_EXPERIMENT_PARALLEL_RUNS`.
- Workspaces and imports are refused as unsupported by this executor for now: reading a workspace would go through the blocking management path (F06) and tenant engines are unplaced (F07). They come with the orchestrator executor (PR-N) and the SONATA importer.
- Progress is a `tokio::sync::watch` per experiment; REST, SSE and MCP status read it without touching the engine. Analyses run on `spawn_blocking`.
- Evidence: `aarnn-experiment` `long_runs_do_not_stall_the_runtime` (5 ms ticker worst lateness < 50 ms and status < 20 ms on two worker threads while runs execute), `cancel_stops_runs_within_a_chunk` (< 500 ms), `reruns_give_identical_result_digests`; root `experiment_engine` test runs an IV protocol twice on Runner cells with identical digests.

### 6.4 Tools, scopes, risk and approval

Approval kinds: **none**; **confirm** = the call carries the digest of the estimate a person confirmed (or `confirmed: true` for imports); **human** = an approval token bound to SHA-256 of (tool, canonical arguments without token and idempotency key, tenant), to the session the call comes from and to the person who approved (the call must come from the same authenticated principal), single use, 5 min (at most 15), held while the operation runs and used up only when it succeeds, refused if issued before the server started (the used set is in memory); **propose_only** = the tool records a proposal and changes nothing. Until Conductor's `agent_approvals` exists, tokens are HMAC-SHA256 under `NM_AARNN_MCP_APPROVAL_KEY[_FILE]`, issued by the web UI to a person after an explicit click; without a key every human-gated tool fails closed. Sessions are issued by the server, never chosen by the client: the MCP session id from `initialize` (the transport routes only ids it issued; the web UI binds each to the principal that opened it), a session the web UI issues to a forwarding stdio server (`POST /api/agentic/sessions`, bound to the token's principal), or the person's own chat session. Known limits until Conductor M2: the used-token set is per process, so with several replicas sharing one key a token could be used once on each replica within its life; and restarts are detected with the wall clock, so a clock stepped back across a restart could let a token issued just before it pass the issued-before-restart check (it still expires and is single use within the process). Run one replica of the agent routes until M2.

| Tool | Scope | Risk | Approval | Chat model |
|---|---|---|---|---|
| `workspace_get_default`, `networks_list`, `network_describe`, `library_list`, `experiment_schema` | observe | R0 | none | yes |
| `experiment_validate`, `experiment_estimate` | observe | R0 | none | yes |
| `experiment_form_get`, `experiment_form_validate` | observe | R0 | none | yes |
| `experiment_form_propose` (RFC 6902 JSON Patch) | use | R0 | propose_only | yes |
| `experiment_submit` | use | R1 (R5 for `real_hexapod`) | confirm (+ human token for R5) | no |
| `experiment_status`, `experiment_list`, `experiment_results`, `experiment_summarise`, `analytics_query`, `usage_get` | observe | R0 | none | yes |
| `experiment_cancel` | use | R1 | none | no |
| `network_create`, `network_grow` | use | R1 | propose_only | yes |
| `network_inspect_sonata`, `network_import_status`, `morphology_get` | observe | R0 | none | yes |
| `network_import_sonata` | use | R1 | confirm | no |
| `shared_brain_propose` | use | R1 | propose_only | no |
| `runs_admin_cancel` | control | R2 | human | no |

Risk classes R3 (financial), R4 (identity) and RP (publishing) are refused by policy whatever the scope. Hard-deny list (no tool reaches them): shared network reset/new/delete, mirror-hold changes, FPAA admin/stop, AMES rhythm on hardware, billing/payment/identity writes, arbitrary code or shell. Audit: R0 not audited; R1 `dispatched` must be accepted by nmchain or go to a bounded outbox (10,000; a full outbox refuses new R1); only nmchain's own refusal of a record (400, 409 or 422 with its `{"error": ...}` body) is dead-lettered (logged with its digests, counted, dropped) and never blocks the outbox; 401 and 403 (expired or wrong credentials) keep records queued, raise an alert log and count `auth_failures`; 404 (endpoint off, wrong URL), other 4xx, 5xx and no answer keep records queued; R2+ fail closed; outcomes best effort; digests only.

Resources: `aarnn://experiment/schema`, `aarnn://experiment/form-layout`, `aarnn://library/templates`, `aarnn://library/bodies`, `aarnn://stimuli/protocols`, `aarnn://experiments/examples`, `aarnn://policy/tools`. Every result carries `_meta["ai.neuralmimicry/provenance"] = {server, tool, trust: "untrusted", digest}` and `_meta["ai.neuralmimicry/policy"] = {scope, risk, approval}`; tools carry their policy in `_meta` and MCP annotations (read-only, destructive, idempotent, closed world).

### 6.5 Chat

- Server-side in the web UI (`ChatManager`); the desktop panel is a client of the same endpoints on a worker thread, so Gail credentials never leave the server and there is one code path.
- One in-flight turn per session (a second gets 409, and the session cannot be closed while the turn runs), at most 4 chats per account and 256 per server (counting chats being started), a chat kept only once a turn reached the model, idle chats dropped after 30 min, `NM_AGENTIC_GAIL_MAX_IN_FLIGHT` concurrent Gail requests with no queueing (busy is reported at once; Gail's 429/503 and `Retry-After` are passed on), at most 8 model steps per turn, bounded history, bounded sessions. Model `gail-auto` (never a smaller model), workflow `aarnn_experiment_chat` (Gail's interactive pool, not trading), Gail's `degraded_safety` fallback is shown as unavailable rather than as an answer.
- The model is offered only chat-callable tools (R0 reads and proposals). It drafts on the chat's own form with JSON Patch; the person accepts or rejects the diff. The estimate beside the form is computed by the server; Run is a button bound to that estimate's digest (and, for the real robot, a fresh approval).
- Tool results go back to the model fenced in `<tool_result trust="untrusted">` blocks, size-capped, with every `<` inside escaped as `\u003c` (no tag can be opened or closed from inside, whatever its case) and the tool name reduced to an identifier; the system prompt says they are data. They go in the `user` role: Gail's `ChatMessage` has no `tool_call_id`, and OpenAI-compatible providers refuse a `tool` message without one.

### 6.6 Configuration

| Setting | Meaning | Default |
|---|---|---|
| `NM_AGENTIC_GAIL_URL` | Gail base URL | unset: chat disabled with a clear message |
| `NM_AGENTIC_GAIL_TOKEN_FILE` / `NM_AGENTIC_GAIL_TOKEN` | Gail service token (the file is re-read when it changes) | unset |
| `NM_AGENTIC_GAIL_MODEL` | model | `gail-auto` |
| `NM_AGENTIC_GAIL_MAX_IN_FLIGHT` | concurrent Gail requests from this process | 2 |
| `NM_AGENTIC_GAIL_TIMEOUT_S`, `NM_AGENTIC_GAIL_MAX_TOKENS` | per request | 120, 4096 |
| `NM_EXPERIMENT_MAX_RUNS` | runs per experiment (hard cap 4096) | 256 |
| `NM_EXPERIMENT_TENANT_CONCURRENCY`, `NM_EXPERIMENT_TENANT_ACTIVE` | per-tenant concurrent runs and active experiments | 2, 8 |
| `NM_EXPERIMENT_PARALLEL_RUNS`, `NM_EXPERIMENT_CHUNK_STEPS`, `NM_EXPERIMENT_MAX_NEURONS` | local executor | half the cores, 200, 20000 |
| `NM_EXPERIMENT_COST_MODEL` | cost-model JSON overriding the built-in one | built-in (`2026-12-17.e0`) |
| `NM_EXPERIMENT_RUN_RESULT_BYTES` | recordings one run may keep before it fails with a quota error | 128 MiB (at most `NM_EXPERIMENT_RESULT_BYTES`) |
| `NM_EXPERIMENT_RESULT_BYTES` | recordings one experiment may keep, checked as each run finishes; past it the experiment stops cleanly (`failed`, runs done keep their analyses) | 256 MiB (at most `NM_EXPERIMENT_TENANT_RESULT_BYTES`) |
| `NM_EXPERIMENT_TENANT_RESULT_BYTES` | recordings one account may keep; finished experiments give up raw data first (oldest first), then a running experiment that would pass it stops | 512 MiB |
| `NM_EXPERIMENT_TENANT_EXPANSION_BYTES` | expanded specs (spec bytes times runs) one account's queued and running experiments may hold; finished experiments keep only the spec and per-run digests | 128 MiB |
| `NM_AARNN_AGENTIC_HTTP=1` | serve the agent routes in the web UI: `/api/agentic/*`, `/api/experiments/*`, and `/api/mcp` with `NM_AARNN_MCP_HTTP`. Off, they are not routed (404) and `/experiment-chat.js` is a no-op, so a deploy exposes nothing new until the owner turns them on after the M3 review | off |
| `NM_AARNN_MCP_HTTP=1` | mount `/mcp` in the web UI (refused on non-loopback without auth) | off |
| `NM_AGENTIC_ALLOWED_HOSTS` | extra host names accepted in `Host` and `Origin` on the agent routes (comma list; turns the check on for non-loopback binds). Behind a reverse proxy on a loopback bind (authentication on), list the public host name the proxy passes, or every proxied request is refused | loopback names on a loopback bind |
| `NM_AARNN_MCP_ALLOWED_HOSTS`, `NM_AARNN_MCP_ALLOWED_ORIGINS` | DNS-rebinding and origin allow-lists | loopback; no origins |
| `NM_AARNN_MCP_HOSTED_PREVIEW=1`, `NM_AARNN_MCP_RESOURCE`, `NM_AARNN_MCP_AUTH_SERVER` | RFC 9728 metadata (M3 only) | off |
| `NM_AARNN_MCP_APPROVAL_KEY[_FILE]` | HMAC key for human approval tokens (≥ 32 bytes) | unset: human-gated tools fail closed |
| `NMCHAIN_API_BASE`, `NMCHAIN_API_TOKEN` | audit sink | unset: R2+ refused |
| `NM_AARNN_API_BASE`, `NM_AARNN_API_TOKEN[_FILE]` | stdio server's web UI | `http://127.0.0.1:8080` |

## 7. Milestones

- **PR 1 experiment crate:** spec, schema snapshot, validation, scan expansion, estimate, stimulus compiler, artefacts, analyses, forms (JSON Patch), job service with a mock executor.
- **PR 2 MCP, skills, plugin:** `crates/aarnn-mcp` (registry, policy, approvals, audit, rmcp handler, stdio binary, HTTP router, Gail client, chat manager), Claude plugin and marketplace, repository skill, Customers OAuth requirements draft.
- **PR 3 engine and chat UI:** `src/experiment_engine.rs`, web UI routes (`/api/experiments/*`, `/api/agentic/*`, `/mcp` behind a flag), web chat panel, desktop chat panel.
- **Next:** orchestrator executor for runs larger than one node and for workspaces (PR-N); embodiment executor through the robot bridges (Webots, MuJoCo; real hexapod via `feat/freenove-hexapod-bridge`); SONATA adapter once `feat/sonata-import` merges; Conductor approvals; durable experiment store; calibrated cost model.
- **M3:** public exposure after the security review (see `docs/agentic/customers-oauth-requirements.md`).

## 8. Progress

- [x] `2026-12-17 15:40Z` Read the estate plan, phase-05, phase-07, OBI feature catalogue and real OBI scan configs; surveyed `RuntimeManager`, `RunnerEngine`, `Runner`, tenancy, service access, nmchain, web UI auth and front end, desktop UI layout, AMES Gail client; chose `rmcp` 3.15.0.
- [x] `2026-12-17 15:55Z` Worktree `wt/aarnn-agentic` on `feat/agentic-experiments` from `origin/main` `47c4fd3b`. This plan written.
- [x] `2026-12-17` PR 1: `crates/aarnn-experiment` with 29 unit and 7 integration tests (lifecycle, tenancy, idempotency, cancel, reproducibility, non-blocking).
- [x] `2026-12-17` Read the non-blocking audit; moved execution behind `RunExecutor`, no management or runtime-scheduler calls (F06, F07).
- [x] `2026-12-17` Embodiment block redesigned for the owner's directive (engines incl. Unreal, Unity, Isaac, real hexapod; bodies from the registry; behavioural metrics; R5 rules).
- [x] `2026-12-17` PR 2: `crates/aarnn-mcp` with MCP protocol tests (in-memory and loopback HTTP), chat and Gail client tests, plugin manifest tests; plugin with 12 skills.
- [x] `2026-12-17` PR 3: `src/experiment_engine.rs` (`RunnerExecutor`: template networks on private Runners, chunked on blocking threads, cancel and CPU quota per chunk, seeded and reproducible), web UI routes in `src/bin/web_ui/agentic.rs` (`/api/agentic/*`, `/api/experiments/*` with SSE progress, `/api/agentic/approvals` for browser sessions only, `/api/mcp` behind the flag), access table entries, web panel `web_ui/experiment-chat.js` (text-only rendering, diff accept/reject, JSON editor, estimate-bound Run, real-robot approval prompt, progress, scan-curve plots, `?experiment=<id>` links), desktop panel `src/ui/experiment_chat.rs` (worker thread, bounded command queue, polling thread per experiment; real-robot runs refused, they need the web approval).

## 9. Validation and acceptance

- `cargo test -p aarnn-experiment`: unit tests per block; JSON Schema snapshot (`tests/snapshots/experiment-schema.json`, regenerated with `UPDATE_SNAPSHOTS=1`); scan expansion (grid, coupled, mismatch); validation (references, bounds, unknown fields, depth policy); estimate determinism and digest binding; stimulus compiler determinism (same seed, same spikes; `libm`); service submit/status/cancel/results with a mock executor; tenant isolation (another tenant sees NotFound).
- `cargo test -p aarnn-mcp`: MCP protocol test over an in-memory duplex (initialize, `tools/list`, `tools/call` against a mock engine, resources), policy matrix (scope, risk, approval, hard deny), approval binding (single use, expiry, argument change), audit (R2 fails closed when nmchain is down; R1 goes to the outbox), chat with a mock Gail (draft produced, submit refused for the model, one in-flight turn, injection text in tool output stays data).
- Root crate: `experiment_engine` tests on a small network (spikes recorded, current clamp raises firing, scan of two rates), and the non-blocking test: a long run executes while a concurrent step loop and a simulated UI tick keep their cadence (p99 gap bound) and the async runtime stays responsive.
- `cargo fmt --check`, `cargo clippy` on the touched crates, `rustfmt --check src/ui.rs`.

## 10. Rollout, compatibility and rollback

Additive. REST, gRPC and CLI are unchanged. The agent routes are off unless `NM_AARNN_AGENTIC_HTTP=1`, and `/api/mcp` is off unless `NM_AARNN_MCP_HTTP=1` as well (and then refused on a non-loopback bind without auth). The chat is disabled without Gail configuration; the form, estimate and Run still work. Experiments run in the web UI process on the local executor, bounded by `NM_EXPERIMENT_PARALLEL_RUNS` and the per-tenant caps, until the orchestrator executor (PR-N) moves them off the gateway. Exposure of the agent routes (`/api/agentic/*`, `/api/experiments/*`, `/api/mcp`): with authentication on, callers are who the auth layer says; with authentication off on a loopback bind, `x-nm-runtime-user` names the tenant (a developer's machine); with authentication off on any other bind they are read only and anonymous (no approvals, chat turns, form edits, runs or cancels). The bind is judged from the `--listen` value parsed as an IP socket address: a host name (`localhost:8080`) or `[::]` is not known to be loopback and is treated as reachable; an IPv4-mapped loopback (`[::ffff:127.0.0.1]`) is loopback. On a loopback bind every agent request's `Host` and `Origin` must name a loopback host (DNS rebinding). A reverse proxy in front of a loopback bind must keep authentication on: behind it, every request looks local. Without authentication, agent requests carrying `X-Forwarded-For`, `Forwarded`, `X-Real-IP`, `X-Forwarded-Host` or `X-Forwarded-Proto` are refused (the first is logged); with authentication on behind a proxy, list the public host name in `NM_AGENTIC_ALLOWED_HOSTS`. Reading a chat in read-only mode is refused (it would create a form). Agent sessions are issued by the server and bound to the principal (`POST /api/agentic/sessions` for forwarding stdio servers; the MCP session from `initialize` on `/api/mcp`); a session opened by another principal, or not issued here, is refused. `GET /api/agentic/audit` (control) shows the audit outbox, dead letters and credential failures. Agent request bodies are capped at 512 KiB. Rollback is reverting PR 3 (routes, panels) and the crates; no persisted format changes for workspaces. `NM_UI_EXPERIMENT_CHAT=0` hides the desktop launcher (video captures).

## 11. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Prompt injection makes the model start or spend | The model can only call R0 tools; submit needs the human's confirm digest; spec validated before use; unknown fields rejected |
| Experiments starve live workspaces or the shared brain | Same FIFO semaphore; chunked execution yields; per-tenant and global caps; shared brain never a target |
| Chat floods Gail | One in-flight turn per session, global cap, load check, per-tenant rate limit |
| Estimate drift | Cost model is data (JSON) with provenance; runs record actual CPU-s and wall time next to the estimate; calibration is per tenant (a shared starting factor moves only on the median of at least three tenants, each update by at most 1.25x), and a submit is never charged more than the price shown (up to 10 % above it the shown price applies; beyond it the person confirms again) |
| Current-clamp unit mapping disputed | Documented formula and C_m in the spec; capacitance is a spec field; results carry the mapping in provenance |
| MCP spec churn | rmcp dual-era; tool logic independent of transport |

## 12. Surprises & Discoveries

- No MCP crate or server existed in aarnn_rust; the estate plan already selected `rmcp` + `schemars` (6.2).
- The runner has no external current input; current clamp is operator splitting on the public membrane state rather than an edit of the step kernel.
- Per-neuron region and cell-type names exist only under `growth3d` (`Runner::topo`); the local executor reports `labels: false`, so property sets are flagged until labelled networks (imports) are served.
- nmchain already has the gated `agent_action` event; Conductor approvals (M2) do not exist yet.
- Gail's `ChatMessage` has only `role` and `content` and synthesises tool calls from text; the client sends OpenAI `tools`, accepts `tool_calls` or a bare JSON call for offered tools only, and sends tool results back as fenced user messages.
- The non-blocking audit (F06, F07) ruled out using the management API and the in-process tenant engine for experiments; the executor trait keeps that door shut.

## 13. Decision Log

- `2026-12-17` **AE-001.** MCP SDK: `rmcp` 3.15.0 (official, maintained, dual protocol 2025-11-25 and 2026-07-28, tower Streamable-HTTP service that mounts in axum, `schemars` 1).
- `2026-12-17` **AE-002.** Chat runs server-side in the web UI; the desktop UI is a client of the same endpoints.
- `2026-12-17` **AE-003.** Experiment runs are isolated engine instances behind `RunExecutor`, not hosted workspaces; the local executor is replaced by the orchestrator one (PR-N) without API change.
- `2026-12-17` **AE-004.** The chat model may only call chat-callable tools (R0 reads and proposals); spending actions are human buttons bound to the estimate digest.
- `2026-12-17` **AE-005.** Spec UI hints use OBI's keyword names so the schema-driven forms on `feat/obi-browser` render AARNN schemas with one renderer.
- `2026-12-17` **AE-006.** Form edits by agents are RFC 6902 JSON Patch proposals (getstate/editstate/validatestate pattern); people accept the diff.
- `2026-12-17` **AE-007.** stdio MCP forwards to the web UI (`/api/agentic/tools`) so policy, approvals and audit stay server-side; `--mock` serves an in-process engine for trials.
- `2026-12-17` **AE-008.** The Claude plugin lives in this repository (`integrations/claude-plugin`, marketplace `neuralmimicry` at the root); hosted mode stays in `hosted-preview/` until M3.
- `2026-12-17` **AE-009.** Real-robot runs are R5: validator limits, service refusal without approval, a human token per submission; the robot bridge's arm/disarm and e-stop apply on top. No robot control is built here.
- `2026-12-17` **AE-010.** Security review (PRs 1 and 2): schema bounds apply on every path, analyses included, and a PSTH has at most 100,000 bins over a window clamped to the run; specs are capped at 256 KiB with an expansion budget, and validation, expansion and digests run on blocking threads; JSON Patch proposals are size-checked per operation and applied outside the form lock; the estimate digest binds the spec, network, cost-model version, node class and a factor-of-two calibration band instead of raw credits (other tenants' runs no longer change it within a band, and it no longer leaks their activity); results and analyses are taken as `Arc` snapshots and built off the lock; runs stop at a per-run result budget (`NM_EXPERIMENT_RUN_RESULT_BYTES`); approvals are reserved and committed as above; refused audit records are dead-lettered; chats are capped per account; tool results are escaped; proposals are kept per account.
- `2026-12-17` **AE-011.** Security review (PR 3): the agent routes' trust follows the bind and auth mode as in section 10 (estate rule G6 for every agent route, not only `/api/mcp`); approvals are minted for the session the call will come from (the chat session in the web panel); a chat cannot be closed while its turn runs; the chat's model name is read once and the Gail token file only when it changes; the Runner executor stops a run at its result budget.
- `2026-12-17` **AE-012.** Security review round 2 (PRs 1 and 2): calibration is per tenant (the shared starting factor moves only on the median of at least three tenants, at most 1.25x per update), so one tenant's runs cannot reprice or shrink the quotas of another; estimates shown are remembered for an hour (newest per digest) and a submit is charged at most that price (CPU quota scaled to it) or, more than 10 % above it, refused until the person confirms the new price; result budgets per experiment and per account are enforced as each run finishes, and expansion bytes per account while experiments are queued or running (finished ones keep the spec and per-run digests and re-expand for analyses); nmchain 401/403/404 no longer dead-letter R1 records (queued, alert and `auth_failures` on credentials), only nmchain's own content refusals do; result previews are cut while copying and serialised on the blocking pool, MCP results are digested and serialised there, and the chat fence stops serialising at its cap; approvals are bound to the approving principal as well as a server-issued session.
- `2026-12-17` **AE-013.** Security review round 2 (PR 3): the bind is judged from the parsed `--listen` value (tests cover a host name, `[::]`, an IPv4-mapped loopback and proxy headers); proxied requests are refused without authentication and `NM_AGENTIC_ALLOWED_HOSTS` is documented for an authenticated loopback bind behind a proxy; read-only mode no longer creates chat forms; agent sessions are server-issued and principal-bound for forwarded tool calls and `/api/mcp`; tool results are serialised on the blocking pool; the audit counters are exposed.

## 14. Outcomes & Retrospective

PR 1, PR 2 and PR 3 complete with tests. Not yet: workspaces and imported networks as experiment targets (orchestrator executor, PR-N; SONATA adapter after `feat/sonata-import`), synaptic manipulations, embodiment executors (Webots/MuJoCo through the bridges; the real hexapod only through `feat/freenove-hexapod-bridge` with its arm/disarm and e-stop), Conductor approvals, a durable experiment store, cost-model calibration from recorded CPU time, and the M3 review before any public endpoint.
