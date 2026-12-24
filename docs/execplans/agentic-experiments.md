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
 web UI chat panel ──┐                         Claude Code (stdio)      agents (HTTP, internal)
 desktop chat panel ─┤ /api/agentic/chat/*            │                        │ /mcp (flagged)
                     ▼                                ▼                        ▼
            ChatManager (one in-flight turn/session, global Gail cap) ── ToolRegistry ── rmcp ServerHandler
                     │  Gail /v1/chat/completions (gail-auto, native tools)     │ policy: scope, risk, approval,
                     │                                                          │ hard deny, audit (nmchain)
                     ▼                                                          ▼
                                       AarnnBackend (in-process in web_ui; REST client for stdio)
                                                          │
                                       ExperimentService (aarnn-experiment): validate, expand, estimate,
                                       bounded per-tenant and global admission, async runs, artefacts
                                                          │
                                       RuntimeExperimentExecutor (src/experiment_engine.rs)
                                       RuntimeManager semaphore ─ spawn_blocking chunks ─ Rayon per step
```

### 6.2 Experiment spec (schema version 1)

Blocks mirror OBI's scan config, native to AARNN:

| Block | Kind | Elements |
|---|---|---|
| `info` | single | name, description, tags |
| `scan_type` | single | `grid` (Cartesian product) or `coupled` (zip; equal lengths) |
| `initialise` | single | network (`workspace` / `template` / `imported`), duration, development (growth) period, seed, `v_init`, `dt` (bounded), fidelity policy (depth may only be kept or raised; numerical profile `reference` or `gpu_where_certified`), membrane capacitance for current conversion, initial neuromodulator levels, biomimicry for templates |
| `neuron_sets` | dictionary | `all`, `population`, `ids`, `property` (cell type, region, modality, label), `topology_class` (multipolar, unipolar, pseudo-unipolar, bipolar, anaxonal), `region`, `predefined` (imported node sets), `combined` (union/intersection/difference) |
| `timestamps` | dictionary | `single`, `regular`, `explicit` |
| `distributions` | dictionary | constant, uniform, exponential, gamma, normal, log-normal, Poisson, integer constant/uniform/discrete |
| `stimuli` | dictionary | absolute current clamp (constant, linear ramp, multi-pulse, sinusoid, normal noise, Ornstein-Uhlenbeck), relative current clamp (% of rheobase), spike inputs (Poisson, sinusoidal Poisson, synchronous, frequency/interval repeating synchronous, ISI-distribution replay, spike-time-distribution replay, explicit spike train), sensory modality drive, neuromodulator pulse, layer-rhythm field |
| `recordings` | dictionary | spikes, membrane voltage, synaptic currents (AMPA/NMDA/GABA), neuromodulators, population rate, robot telemetry |
| `synaptic_manipulations` | dictionary | scale weight, disconnect, scale release probability, receptor block |
| `neuronal_manipulations` | dictionary | threshold offset, silence (hyperpolarising clamp), Izhikevich parameter scale |
| `embodiment` | optional single | simulator (Webots/MuJoCo), world, robot, closed loop, sensors, actuators, real-time factor |
| `analyses` | list | firing rates, PSTH, ISI statistics, IV curve, FI curve, response comparison, neuromodulator summary |

Every numeric field carries units, limits and OBI-compatible UI hints (`ui_element`, `units`, `group`, `group_order`, `parameter_order_priority`, `reference_types`), so forms, the chat and validation render one spec. Any field typed as a scan (`float_parameter_sweep`, `int_parameter_sweep`) may be a list. All structs deny unknown fields, which also rejects prompt-injected keys such as `growth_enabled: false`.

Current clamp enters the membrane by operator splitting: before each step, `dv = I · dt / C_m` (I in nA, C_m in pF, so `dv[mV] = 1000 · I[nA] · dt[ms] / C_m[pF]`). The default C_m is 100 pF (Izhikevich 2007, *Dynamical Systems in Neuroscience*, regular-spiking cell). Relative clamps use each cell's rheobase from its Izhikevich saddle-node (`I_rh = (5 − b)² / 0.16 − 140` in model units), converted with the same C_m. Spike inputs into sensory cells use the normal sensory path; into hidden or output cells they force the cell to its spike peak for that step, so the spike propagates through the network's real synapses, delays and neuromodulated transmission.

### 6.3 Execution, non-blocking and distribution

- `submit` validates, expands, estimates, checks the confirmation digest and the tenant's admission bounds, records the experiment and returns at once. A dispatcher task per experiment starts runs under a per-tenant semaphore and a global semaphore; nothing waits on a run inside a request.
- Each run is an isolated `RunnerEngine` built from a snapshot copy of the tenant's network (the original is never modified unless the spec asks to keep the result as a new network). Engines are built and stepped on `spawn_blocking` while holding one `RuntimeManager` compute permit, the same bounded, FIFO-fair pool that steps hosted workspaces, so experiments and live workspaces share cores fairly and never oversubscribe the node.
- Long runs execute in chunks (at most `NM_EXPERIMENT_CHUNK_MS` of wall time, default 50 ms, or the end of a recording window), releasing the permit between chunks so live workspaces keep stepping. Cancellation is checked every step.
- Each step uses Rayon inside the runner (multi-core); scan points run concurrently (multi-run). Running experiment runs count toward `RuntimeMetrics.demand_ratio`, so the Continuum autoscaler recruits nodes under load (scale-out). Phase 3 moves runs whose estimate exceeds one node to the orchestrator as an isolated cluster network.
- Progress is a `tokio::sync::watch` per experiment; the chat and REST read it without polling the engine.

### 6.4 Tools, scopes, risk and approval

Approval kinds: **none**; **confirm** = the call must carry the estimate digest the human confirmed (the chat UI collects it with an explicit click; skills instruct agents to ask the human); **human** = an approval token bound to the operation hash (SHA-256 of tool name, canonical arguments and target), single use, expiring (default 15 min). Until Conductor's `agent_approvals` exists, tokens are HMAC-SHA256 under `NM_AARNN_MCP_APPROVAL_KEY`, issued only to a human session holding the target's control level; without a key every human-gated tool fails closed.

| Tool | Scope | Risk | Approval | Audit | Chat LLM may call |
|---|---|---|---|---|---|
| `networks_list` | `aarnn:observe` | R0 | none | local | yes |
| `network_describe` | `aarnn:observe` | R0 | none | local | yes |
| `network_create` | `aarnn:use` | R1 (own tenant) | confirm | nmchain, outbox | no (UI action) |
| `network_grow` | `aarnn:use` | R1 (own tenant) | confirm | nmchain, outbox | no (UI action) |
| `network_import_sonata` | `aarnn:use` | R1 (own tenant) | confirm | nmchain, outbox | no |
| `experiment_schema` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_draft` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_validate` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_estimate` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_submit` | `aarnn:use` | R1 (own tenant, compute) | confirm | nmchain, outbox | **no** (human confirm only) |
| `experiment_status` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_list` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_cancel` | `aarnn:use` | R1 (own runs) | none | nmchain, outbox | no (UI action) |
| `experiment_results` | `aarnn:observe` | R0 | none | local | yes |
| `experiment_summarise` | `aarnn:observe` | R0 | none | local | yes |
| `analytics_query` | `aarnn:observe` | R0 | none | local | yes |
| `shared_brain_status` | `aarnn:observe` | R0 | none | local | no |
| `shared_brain_propose` | `aarnn:use` | R1 (shared target) | human | nmchain, outbox | no |
| `runs_admin_cancel` | `aarnn:control` | R2 | human | nmchain, **fail closed** | no |

Hard-deny (never registered, refused by name even if added): shared-network `reset`/`new`/`delete`/`stop`, mirror-hold or Gail mirror changes, workspace delete (R5 in v1), FPAA `admin/stop`, AMES `rhythm` on hardware, any billing, payment, token grant or transfer, identity writes.

Read-only resources: `aarnn://experiment/schema`, `aarnn://experiment/ui-hints`, `aarnn://stimuli/protocols` (IDRest, IV, APWaveform, IDThreshold, sAHP, SineSpec, Ramp, noise, Poisson drive, ...), `aarnn://models/library` (tenant networks and templates), `aarnn://experiments/examples`.

Every result carries `_meta["ai.neuralmimicry/provenance"] = {server: "aarnn", tool, trust: "untrusted", digest}` and `_meta["ai.neuralmimicry/policy"] = {scope, risk, approval}`.

### 6.5 Chat

- Server-side in the web UI (`ChatManager`); the desktop UI is a thin client of the same endpoints, so Gail credentials never leave the server and there is one code path.
- One in-flight turn per session (busy sessions get 429), a global cap on concurrent Gail requests (`NM_AGENTIC_GAIL_MAX_IN_FLIGHT`, default 2), per-tenant turn rate limit, bounded history and tool-iteration cap (8). Gail's `/v1/status/orchestration` load is consulted first; when Gail is saturated the chat says so instead of queueing more work. Model `gail-auto` (never a smaller model), `X-Gail-Session-Id` for prompt-cache affinity, workflow `aarnn_experiment_chat` (interactive pool), prompts containing trading markers are refused.
- The model may call only R0 tools. It produces a draft; the server validates it against the schema before it reaches the form. Submission, cancellation and network creation are buttons the human presses.
- Tool results enter the model's context inside a delimited untrusted block, stripped of control characters and size-capped; the system prompt tells the model they are data.

### 6.6 Configuration

| Setting | Meaning | Default |
|---|---|---|
| `NM_AGENTIC_GAIL_URL` | Gail base URL | unset: chat disabled with a clear message |
| `NM_AGENTIC_GAIL_TOKEN_FILE` / `NM_AGENTIC_GAIL_TOKEN` | Gail service token (Customers-issued) | unset |
| `NM_AGENTIC_GAIL_MODEL` | model | `gail-auto` |
| `NM_AGENTIC_GAIL_MAX_IN_FLIGHT` | global concurrent Gail requests | 2 |
| `NM_AGENTIC_GAIL_TIMEOUT_S` | per request | 120 |
| `NM_AGENTIC_GAIL_MAX_LOAD` | Gail in-flight+waiting above which chat defers | 8 |
| `NM_EXPERIMENT_MAX_RUNS` | runs per experiment | 256 |
| `NM_EXPERIMENT_TENANT_CONCURRENCY` | concurrent runs per tenant (tenancy: plan's running-network limit) | 2 |
| `NM_EXPERIMENT_CHUNK_MS` | wall time per chunk before yielding | 50 |
| `NM_EXPERIMENT_COST_MODEL` | path of a cost-model JSON overriding the built-in one | built-in |
| `--enable-mcp` / `NM_AARNN_MCP_HTTP=1` | mount `/mcp` | off |
| `NM_AARNN_MCP_APPROVAL_KEY` | HMAC key for human approval tokens | unset: human-gated tools fail closed |
| `NM_AARNN_API_BASE`, `NM_AARNN_API_TOKEN` | stdio server's REST backend | `http://127.0.0.1:8080` |

## 7. Milestones

- **P0 (this PR set, docs):** this plan.
- **P1 experiment crate (PR 1):** spec, schema snapshot, validation, scan expansion, estimate, stimulus compiler, artefacts, analyses, run service with a mock executor; unit tests.
- **P1 engine + MCP + skills (PR 2):** `src/experiment_engine.rs`, runtime compute slot, `crates/aarnn-mcp` (registry, policy, approvals, audit, rmcp handler, stdio binary, HTTP router), web UI REST and `/mcp` (flagged), skills; MCP protocol test, non-blocking test.
- **P2 chat (PR 3):** chat manager and Gail client, web panel, desktop panel; chat test with a mock Gail.
- **P3 (next):** orchestrator placement for runs larger than one node; embodiment execution (Webots/MuJoCo closed loop through the existing robot I/O); SONATA importer binding; Conductor approvals; durable experiment store; calibrated cost model from measured runs.
- **P4 (M3):** public exposure after the security review.

## 8. Progress

- [x] `2026-12-17 15:40Z` Read the estate plan, phase-05, phase-07, OBI feature catalogue and real OBI scan configs; surveyed `RuntimeManager`, `RunnerEngine`, `Runner`, tenancy, service access, nmchain (agent_action on origin/main), web UI auth and front end, desktop UI layout, AMES Gail client; confirmed no MCP crate in the estate and chose `rmcp` 3.15.0.
- [x] `2026-12-17 15:55Z` Worktree `wt/aarnn-agentic` on `feat/agentic-experiments` from `origin/main` `47c4fd3b`. This plan written.

## 9. Validation and acceptance

- `cargo test -p aarnn-experiment`: unit tests per block; JSON Schema snapshot (`tests/snapshots/experiment-schema.json`, regenerated with `UPDATE_SNAPSHOTS=1`); scan expansion (grid, coupled, mismatch); validation (references, bounds, unknown fields, depth policy); estimate determinism and digest binding; stimulus compiler determinism (same seed, same spikes; `libm`); service submit/status/cancel/results with a mock executor; tenant isolation (another tenant sees NotFound).
- `cargo test -p aarnn-mcp`: MCP protocol test over an in-memory duplex (initialize, `tools/list`, `tools/call` against a mock engine, resources), policy matrix (scope, risk, approval, hard deny), approval binding (single use, expiry, argument change), audit (R2 fails closed when nmchain is down; R1 goes to the outbox), chat with a mock Gail (draft produced, submit refused for the model, one in-flight turn, injection text in tool output stays data).
- Root crate: `experiment_engine` tests on a small network (spikes recorded, current clamp raises firing, scan of two rates), and the non-blocking test: a long run executes while a concurrent step loop and a simulated UI tick keep their cadence (p99 gap bound) and the async runtime stays responsive.
- `cargo fmt --check`, `cargo clippy` on the touched crates, `rustfmt --check src/ui.rs`.

## 10. Rollout, compatibility and rollback

Additive. REST, gRPC and CLI are unchanged. `/mcp` is off unless enabled. The chat is disabled without Gail configuration. Removing the `agentic` feature removes every new route. No persisted format changes for workspaces.

## 11. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Prompt injection makes the model start or spend | The model can only call R0 tools; submit needs the human's confirm digest; spec validated before use; unknown fields rejected |
| Experiments starve live workspaces or the shared brain | Same FIFO semaphore; chunked execution yields; per-tenant and global caps; shared brain never a target |
| Chat floods Gail | One in-flight turn per session, global cap, load check, per-tenant rate limit |
| Estimate drift | Cost model is data (JSON) with provenance; runs record actual CPU-s and wall time next to the estimate for calibration |
| Current-clamp unit mapping disputed | Documented formula and C_m in the spec; capacitance is a spec field; results carry the mapping in provenance |
| MCP spec churn | rmcp dual-era; tool logic independent of transport |

## 12. Surprises & Discoveries

- No MCP crate or server existed in aarnn_rust; the estate plan already selected `rmcp` + `schemars` (6.2).
- The runner has no external current input; current clamp is implemented by operator splitting on the public membrane state rather than by editing the step kernel.
- Per-neuron region and cell-type names exist only under `growth3d` (`Runner::topo`); without it neuron sets resolve by population, layer and index.
- nmchain already has the gated `agent_action` event (#8); Conductor approvals (M2) do not exist yet.

## 13. Decision Log

- `2026-12-17` **AE-001.** MCP SDK: `rmcp` 3.15.0 (official, maintained, dual-era, tower Streamable-HTTP service that mounts in axum, `schemars` 1). Alternatives: hand-rolled JSON-RPC (rejected: the NMIDE broker shows the maintenance cost and protocol lag), `mcp-server` crates of smaller projects (rejected: not official, lag the 2026-07-28 revision).
- `2026-12-17` **AE-002.** Chat runs server-side in the web UI; the desktop UI is a client of the same endpoints. Keeps Gail credentials server-side and one code path.
- `2026-12-17` **AE-003.** Experiment runs are isolated engine instances under the runtime manager's existing permit pool, not new hosted workspaces, so they do not churn the NFS workspace store or race the reconciler, and share cores fairly with live workspaces.
- `2026-12-17` **AE-004.** The chat model may only call R0 tools; spending actions are human buttons bound to the estimate digest.
- `2026-12-17` **AE-005.** Spec UI hints use OBI's keyword names (`ui_element`, `units`, `group`, `group_order`, `parameter_order_priority`, `reference_types`) so the schema-driven forms on `feat/obi-browser` can render OBI-derived and AARNN schemas with one renderer.

## 14. Outcomes & Retrospective

Not started.
