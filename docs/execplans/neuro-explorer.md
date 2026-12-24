# Neuro Explorer: native explore, analyse and single-cell features (desktop and web)

This is a living ExecPlan under `.agent/PLANS.md`. Update `Progress`,
`Surprises & Discoveries`, `Decision Log` and `Outcomes & Retrospective`
while work proceeds.

## Purpose and observable outcome

AARNN gets its own model-platform features, built natively in Rust and in
both GUIs (the egui desktop app and the web UI). It does not call any
external model-platform API; it reads local files and AARNN networks only.
Parity with the public brain-model platforms is the floor. The goal is to be
richer and more immersive, and to use AARNN's own advantage: a network can
be put in a body (Webots, MuJoCo, Unreal, Unity, Isaac or the real Freenove
hexapod) and watched side by side with the robot.

Observable outcome of this branch (phase 1 and phase 2):

- Desktop: a **Neuro Explorer** tab with six sub-tabs: Model library (with
  the atlas tree and a SONATA panel), Circuit analytics, Morphology viewer,
  Single-neuron simulation (with synapses), Ion channels and Campaigns.
- Web: a **Neuro Explorer** surface tab with the same views, served by
  `/api/neuro/*`.
- Embody launches a network into a simulated body (MuJoCo first, then
  Webots) with a live co-view: the robot and the brain at the same step.
- Every heavy step runs off the UI thread, the request thread, the
  simulation thread and the engine lock.

## Feature names (stable; other plans and the website refer to them)

| Letter | Feature name | Phase |
|---|---|---|
| (a) | Model library | 1 |
| (b) | Circuit analytics | 1 |
| (c) | Morphology viewer | 1 |
| (d) | Single-neuron simulation | 1 |
| (e) | Synaptome | 2 |
| (f) | Ion-channel explorer | 2 |
| (g) | E-model validation | 2 |
| (h) | Simulation campaigns: grid and coupled scans as background jobs with progress, cancel and a summary plot (h+: across cluster nodes) | 2 (h+: 3) |
| (i) | Brain-region atlas | 2 |
| (j) | Workspaces | 3 |
| (k) | Runs log | 3 |
| (l) | Build workflows | 3 |
| (m) | Analysis panels | 3 |
| (n) | Reports | 4 |
| (o) | Experiment assistant (propose-only, form diff) | 2, with `aarnn-mcp` |
| (p) | Learn | 4 |
| (q) | Logbook | 4 |
| (r) | Import wizards | 2 |
| (s) | Result viewers | 3 |
| (t) | Export bundles | 4 |
| (u) | Glossary | 4 |
| — | **Embody** (put a network in a body; beyond the reference platforms) | 1 hook, 2 launch (simulated engines) |

Accounts, billing, courses and admin are out of scope here. The estate's
Customers and Billing services own them.

## Specification authority and traceability

- Owner directives (17 Dec 2026):
  - replicate the features natively and never call the external platform's API;
  - be more feature-rich, complete and immersive than the reference platform, with embodiment as the advantage;
  - keep AARNN non-blocking, parallel and distributed;
  - make every experiment drivable over MCP and agents with a plain-English chat. The chat proposes; the user disposes.
- Owner biology directives:
  - biomimicry, never simplification;
  - growth stays on;
  - mammalian multipolar cells have the soma on the signal path and the AIS at the soma;
  - Drosophila unipolar cells have the soma off the path and the SIZ on the neurite.
- Owner decisions, final (17 Dec 2026):
  - **D1.** Conductance-based kinetics from the circuit's own NMODL mechanisms (Hodgkin-Huxley) become a new deepest dynamics tier, `DEPTH_HH = 4`. Until the HH engine runs, both GUIs list it as "planned (HH kinetics)" and refuse to select it.
  - **D2.** The real hexapod is armed only on the robot itself. Real-hexapod launch stays disabled in both GUIs, labelled "requires local arming on the robot".
  - **D3.** Hexapod sensor sources are final, not provisional: joint angles are labelled efference-copy estimates; foot contacts are unavailable until foot switches are fitted.
  - **D9.** The hexapod twin moves to the Freenove FNK0052 geometry (done by the hexapod agent). Embody notes this on the hexapod's engines.
- Reference material (owner-local, read only, not in the repository):
  - the feature catalogue and site journey under `~/.cache/obi-data/obi-survey-20261217/features/`, used for the order, form layout and field names;
  - the single-neuron e-code reference runs (`credits-runs/`), which gave the e-code timings.

## Prerequisites and phase boundary

- Stacked on `feat/sonata-import` (draft PR #166, head 9e59f371, the stable SONATA API). Used directly:
  - `aarnn_rust::sonata::{convert, convert_confined}` with `Hooks{progress, cancel}`, `FidelityRequest`, `local_budget()` and `report_summary()`;
  - `fidelity::estimate` (recalibrated 17 Dec: morph 1 costs about 0.4 ms per connection per step), `choose`, `DEPTH_HH`, `DEPTH_HH_EXECUTABLE` and `depth_executable_max()`: the ladder shows each level's estimated ms/step and memory for the circuit, and auto mode's pick with its reason;
  - `MapOptions.body` (`BodyBinding`): the body's ordered neural names label the input and output layers, so Embody binds converted circuits by name. The conversion report's `body_binding` (channels matched and unmatched to cells) is saved beside the network and shown in the Embody check as "cells behind channels";
  - `scan::edge_stats` and `stream::EdgeChunks` for edge statistics at bounded memory;
  - `CircuitStore::morphometrics()`, stored morphologies and `store.topologies`;
  - `channels::ChannelIndex` (`connectome_labels.sonata_channels`, `node_attributes.channel_model`);
  - `SonataError` and `ErrorKind`, mapped to plain-English messages;
  - SWC, ASC and H5 parsing, topology inference with the SIZ, and `inspect`.
- The shared experiment specification (`crates/aarnn-experiment`), `aarnn-mcp` and the chat UI are owned by another branch (`feat/agentic-experiments`). Until they land, this branch keeps the form model behind a small adapter (`neuro_explorer::form`).

## Scope and explicit non-goals

In scope for phase 1:
- (a) Model library
- (b) Circuit analytics
- (c) Morphology viewer
- (d) Single-neuron simulation

Each is built for desktop and web, together with:
- the proposed-change hook for assistants;
- the Embody entry point (body and engine picker, label binding check with per-channel provenance).

In scope for phase 2 (this branch, both GUIs):
- SONATA conversion with progress, cancel, the fidelity ladder and a body binding; streamed edge statistics; stored morphologies; channels;
- (e) Synaptome, (f) Ion-channel explorer, (h) Simulation campaigns, (i) Brain-region atlas;
- Embody launch for simulated engines (MuJoCo, then Webots) with a live co-view;
- the propose-with-diff hook on the campaign and Embody forms.

Non-goals:
- launching the real hexapod from a GUI (D2: armed on the robot);
- campaigns across cluster nodes (h+);
- executing the HH tier (D1: planned) or morphological levels 2–3 (stored, not executed);
- e-model optimisation and ion-channel fitting;
- the SONATA branch's own import dialog (`ImportKind::Sonata`), which stays theirs; the explorer hands a converted network to it.

## Repository orientation

**Shared core (`src/neuro_explorer/`).** It is declared in `src/lib.rs`. The desktop binary re-declares it in `src/main.rs` because the binary owns its own `Runner` type.

| File | What it holds |
|---|---|
| `mod.rs` | Module map. `worker_threads()` and `run_isolated()` run work on the explorer's own Rayon pool (`NM_NEURO_EXPLORER_THREADS`, default cores/4). |
| `library.rs` (a) | Folder scan for networks, SONATA circuits, morphologies, NMODL and NWB. Facets: species, region, cell type, e-type and topology. Licence and provenance from sidecars. Path confinement via `resolve` and `find_morphology`. |
| `network.rs` | `NodeTable` from a runner or a snapshot. It reads `connectome_labels`, including the SONATA mapping's columnar `node_attributes` and licence object. Species-default topology. |
| `analytics.rs` (b) | Pathway matrices (count, possible, weight, E/I). Degree, weight and delay histograms (reservoir-sampled). E/I balance and drill-down. The main scan is parallel over row blocks (Rayon). Chunked versions take the live lock only briefly per chunk. |
| `morph.rs` (c) | Loading, topology and SIZ, morphometrics, Sholl, render geometry and A/B comparison. |
| `measure.rs` (c) | NeuroM-named measurements per structural domain: axon, basal and apical dendrite, neuron morphology and soma. |
| `single_neuron.rs` (d) | Point (tier 0) and compartmental (tier 1–2) simulation with AARNN kernels. Protocols: step, ramp, noise, pulses, sinusoid and e-code families (IDRest, APWaveform, IV, FirePattern) at reference timings, plus holding current and threshold-relative amplitudes. Recording at soma, SIZ and sections. eFEL-named e-features. |
| `form.rs` | Generic experiment forms with `group`, `group_order` and `ui_element`. Value-or-list scans give a coordinate grid. `diff` and `apply_changes` are the proposed-change hook. |
| `embody.rs` | The one Embody planner. Bodies come from `sim/content/embodiments/generated/registry.generated.json` (the profiles `scripts/robot_profiles.py` reads), with the engines that can host each, their acceptance-matrix status (`qa/fixtures/lec-crow/CURRENT.md`) and portability (always "untested" for now). The **binding check** (`binding_check`) is described under Architecture. |
| `sonata_ops.rs` | SONATA in the explorer: the fidelity ladder (HH planned, D1), conversion with a `Task` (progress, cancel), saving to `<library>/converted/`, body binding from the embodiment graph, confinement of a configuration and every file it names, edge populations and streamed `edge_stats`, cells without edges, stored morphologies and morphometrics, the channel index, `SonataError` → user message. |
| `channels.rs` (f) | Channel report from a `ChannelIndex`: mechanisms with NMODL parameters, units, ions read and written; per cell model the section lists, inserted mechanisms and parameters; warnings for missing mechanisms, unsourced inserts, parameters on non-inserted mechanisms, procedures and VERBATIM. Also indexes loose `.mod` files. |
| `synaptome.rs` (e) | Synapse groups placed on a morphology by region and path-distance window (length-weighted, seeded); AMPA, NMDA (Mg block, Jahr & Stevens), GABA-A and GABA-B conductances (dual exponential, decay from the cell's biology), Poisson or volley drive with Tsodyks-Markram short-term plasticity, injected into the single-neuron solver. |
| `campaign.rs` (h) | Campaign form (single-neuron form plus name, grid or coupled, summary feature), axis expansion, a parallel runner with progress and cancel (keeps finished rows), summary series and CSV. |
| `atlas.rs` (i) | Region tree from a hierarchy file in the library (Allen-style `brain_regions.json` / `hierarchy.json` / `structure_graph*.json`), else from region path names; entry and cell counts fold upward; subtree filter. |
| `launch.rs` | Embody launch: refusals (hexapod D2; engines not wired yet), tools lookup, binding files written as `scripts/mujoco_bindings.py` writes them, the brain step (`nn_tcp_server` for a snapshot, `tcp_aer_ipc_bridge` for the open network) and the body step (`aarnn-mujoco`, `scripts/run_webots_embodiment.py`), a supervised session (process groups, readiness, arm file, stop), and the trace tail that feeds the co-view. |
| `mod.rs` | Also `Task` and `ProgressState`: cancel flag and progress shared between a worker and a GUI or web job, with `sonata_hooks()`. |

**Desktop:**
- `src/ui/neuro_explorer.rs` holds the tab. It has a `Job` helper: a worker thread with a channel, a cancel flag and `catch_unwind`; `Job::spawn_task` adds a progress bar.
- `src/ui/neuro_explorer/phase2.rs` holds the SONATA panel, Ion channels and Campaigns tabs, the atlas tree, the synapse preview, Embody launch and the co-view windows, and the generic proposal overlay.
- `src/ui.rs` holds the tab flag, the selectable label and the central-panel hook.

**Web:**
- `src/bin/web_ui/neuro_explorer.rs` holds the phase-1 routes and `src/bin/web_ui/neuro_explorer_phase2.rs` the phase-2 routes (a background job registry, SONATA, channels, synapses, campaigns, atlas, Embody launch and sessions); `src/bin/web_ui.rs` merges them, maps access levels and serves `/neuro-explorer.js`.
- `web_ui/neuro-explorer.js` is the front end; `index.html`, `app.js` (`setSurfaceTab`) and `style.css` are wired to it.
- Routes and access levels:

| Method and path | Level |
|---|---|
| `GET /api/neuro/library` | observe |
| `POST /api/neuro/library/scan` | use |
| `POST /api/neuro/library/upload` | control |
| `GET /api/neuro/forms/single-neuron` | observe |
| `POST /api/neuro/forms/single-neuron/diff` | use |
| `POST /api/neuro/analytics` | use |
| `POST /api/neuro/analytics/drill` | use |
| `POST /api/neuro/morphology` | use |
| `POST /api/neuro/morphology/compare` | use |
| `POST /api/neuro/simulate` | use |
| `GET /api/neuro/embodiments` | observe |
| `POST /api/neuro/embody/check` | use |
| `GET /api/neuro/jobs`, `GET /api/neuro/jobs/{id}` | observe |
| `POST /api/neuro/jobs/{id}/cancel` | use |
| `GET /api/neuro/sonata/fidelity` | observe |
| `POST /api/neuro/sonata/convert` (writes `<library>/converted/`) | control |
| `POST /api/neuro/sonata/edges`, `/edge-stats`, `/cells`, `/morphology` | use |
| `POST /api/neuro/channels` | use |
| `POST /api/neuro/synapses/place` | use |
| `GET /api/neuro/forms/campaign`, `GET /api/neuro/forms/embody` | observe |
| `POST /api/neuro/forms/campaign/diff`, `POST /api/neuro/forms/embody/diff` | use |
| `POST /api/neuro/campaigns` | use |
| `GET /api/neuro/atlas` | observe |
| `POST /api/neuro/embody/launch` | control |
| `GET /api/neuro/embody/sessions`, `GET /api/neuro/embody/sessions/{id}` | observe |
| `POST /api/neuro/embody/sessions/{id}/stop` | control |

**Reused versus new:**
- Reused, not copied:
  - the AARNN kernels: `izh_transition`, `lif_transition`, `graded_*` and the active-dendrite compartment from `aarnn::dynamics`;
  - `AarnnBioParams`;
  - runner snapshots and metadata decoding;
  - `aarnn_sonata` parsing, topology and inspection;
  - the web gateway's auth middleware, access table and workspace snapshot store (`workspace_saved_snapshot`, which takes no engine lock);
  - the embodiment registry.
- New:
  - everything under `src/neuro_explorer/`;
  - the desktop and web views;
  - the measurement set;
  - the e-feature extractor;
  - the cable solver for tiers 1–2;
  - the form adapter;
  - the Embody planner.

## Architecture and safety constraints

**Non-blocking.**
- Desktop work runs in `Job`s.
- Web handlers use `spawn_blocking` plus the explorer's own Rayon pool (`run_isolated`).
- A workspace is analysed from its last saved snapshot, never under the engine lock.
- Live desktop analytics read-lock the runner per chunk (bounded by `chunk_weights`) and report how many steps the network took during the scan.
- Web simulations are limited: two at a time (429 when busy), at most 32 scan coordinates per request, and a capped compute budget.

**Parallel.**
- The analytics row scan is split into Rayon blocks with per-block reservoirs that are merged in proportion to what each saw.
- Scan coordinates and sweeps run on the explorer pool.

**Confinement.**
- Library paths are resolved inside the library root; `..` and absolute paths are refused.
- Uploads go to `<library>/uploads/<user>/`. Only SWC, ASC, MOD and `*.provenance.json` up to 16 MB are accepted, written through a temporary file and a rename.
- Embodiment ids that are not plain names are ignored.

**Propose-only assistants.**
- An assistant (chat, MCP tool or agent) never runs anything.
- It proposes whole form values; `form::diff` turns them into per-field changes. Both GUIs show these over the form, the user ticks which to keep, and only `apply_changes` edits the form.
- Interfaces:
  - desktop: `NeuroExplorer::propose_single_neuron`, plus a paste box;
  - web: `window.NeuroExplorer.propose(values)`, `formValues()` and `POST /api/neuro/forms/single-neuron/diff`.

**Binding check (Embody).** `embody::binding_check` follows the rules of `aarnn_embodiment::aer::Binding`. It reports, per channel:
- Name binding: a network's sensory and output cell labels are matched to the body record's sensor and motor names (`generated/<id>.json`, `io.sensors` and `io.output_names`). Each channel is marked as one of:
  - matched by label;
  - bound by position only (unlabelled network: unverified);
  - a body channel no cell binds;
  - a network cell no body channel matches.
- The 2 ms AER clock (`io.dt_us == 2000`), and whether the network step divides it.
- Model and IO digests, and the network's pinned IO digest (`io_digest` in its labels).
- A blocked `controller_transfer`.
- Where each bound sensor's value comes from on the chosen engine:
  - **real**: measured by the engine, or by a real sensor;
  - **estimated**: e.g. an efference copy of the commanded servo position;
  - **unavailable**.
- For the real Freenove hexapod, the source of each sensor is final (owner decision D3):

  | Sensor | Source |
  |---|---|
  | Joint angles | estimated: efference copy of the commanded servo position, labelled as such |
  | Foot contacts | unavailable until foot switches are fitted |
  | MPU6050 accelerometer and gyroscope | real |
  | OV5647 camera | real |
  | HC-SR04 ultrasonic | real |

  That is 24 of the 34 legacy channels estimated or unavailable. The hexapod's simulated twins carry a note that they move to the Freenove FNK0052 geometry (D9).
- Both GUIs show the summary, the problems, coverage counts by provenance, and every channel.
- The check never claims portability. The acceptance matrix has no passing body × engine row, so every engine is "untested" until a portability check exists (beyond-OBI E2/D3).

**Launch (Embody).**
- Simulated engines only: MuJoCo, then Webots. Unreal, Unity and Isaac are refused until wired. The real hexapod is refused with "requires local arming on the robot" (D2).
- No new bridge: the brain is `nn_tcp_server` (a snapshot: a library file, a converted circuit or a copy of the open network) or `tcp_aer_ipc_bridge` to the desktop's IPC socket (the open network itself, `robot_io` builds). The body is `aarnn-mujoco` or `run_webots_embodiment.py` with the bindings, contract and arm file written to a session folder.
- The binding check must pass; the network is never resized. Portability stays "untested".
- Every process leads its own process group and is stopped with it (SIGTERM, then SIGKILL after 5 s). The desktop stops its sessions when it closes. The web runs bodies headless in lock-step with a step budget (at most 600 000 steps), two at a time.
- Co-view: the trace (`--trace`) is tailed incrementally off the UI thread; the robot view (top and side, root path) and the brain panel (sensors in, motors out, motor activity) show the same frame, chosen by a follow-live slider.

**SONATA.**
- Conversion, edge streaming and cell reads run as jobs (desktop `Job::spawn_task`, web job registry with two slots) whose `Task` feeds `Hooks{progress, cancel}`.
- The web confines a configuration and every file it names to the library before anything is read (`confined_config`, `convert_confined`).
- A converted network is saved to `<library>/converted/<circuit>-<hash>.json`, with its mapping report beside it (`<circuit>-<hash>.report.json`, skipped by the library scan), and referenced by path.
- The fidelity ladder estimates each level from the circuit's row counts (HDF5 headers only, on a worker): virtual cells are inputs, the rest cells capped by "most cells", edge rows stand for connections. The conversion report has the exact costs.
- Desktop "Import into the app…" asks for confirmation, reads the file on a worker and hands the snapshot to the app's import (`ToolImport`, kind SONATA), which applies it on the simulation thread. The explorer follows it with a spinner and elapsed time until the app reports it applied. It is offered only when the app shows its standalone network: a managed network's import runs on the interface thread, which a large snapshot would hold for minutes (a 300-cell point-neuron snapshot took 573 s before the parallel loader on `perf/snapshot-load-parallel`). The web has no runner import: it saves the network to the library, from which a runtime workspace loads it.

**Biology.**
- Passive constants:

  | Cell class | Rm (Ω·cm²) | Cm (µF/cm²) | Ra (Ω·cm) |
  |---|---|---|---|
  | Vertebrate | 20000 | 1 | 150 |
  | Insect (Gouwens & Wilson 2009) | 20800 | 0.79 | 266.1 |

- The SIZ fires through the AARNN kernel. In cable tiers the action potential has a 1 ms width.
- Vertebrate multipolar, bipolar and pseudo-unipolar somata are excitable: they fire a somatic-dendritic spike once 10 mV above the AIS threshold (Kole & Stuart 2008).
- Insect unipolar somata are passive and see the spike through the cell-body fibre.
- A test checks that the unipolar soma/SIZ amplitude ratio is below the multipolar one.

## Milestones

**M1. Phase 1 core (a–d) plus hooks, desktop and web.** Acceptance:
- 18 `neuro_explorer` unit tests pass;
- `cargo check --features ui --bin aarnn_rust --bin web_ui` is clean for the new modules;
- the web access-table tests pass with the new rows;
- the browser-compatibility test covers `neuro-explorer.js`.

**M2. Rebase onto the stable SONATA API** (done 17 Dec on bcd628a1):
- Library previews use `aarnn_sonata::inspect`. Errors are mapped to `SonataError` kinds.
- An "Import and analyse" action runs `aarnn_rust::sonata::convert` on a worker, with a progress bar and cancel wired to `Hooks{progress, cancel}`. The result is loaded through `import_network_json`, never under a shared lock.
- Morphology views use `CircuitStore::morphometrics()` and `store.topologies` where a store is present.
- Whole-circuit analytics over SONATA edges stream through `scan::edge_stats`, `scan::topology_scan` and `stream::EdgeChunks` at bounded memory.
- The fidelity slider and the auto-by-resources toggle come from `map::write_snapshot`'s `FidelityRequest`.

**M3. Phase 2:**
- (e) Synaptome: synapse sets, density over distance, a 3D preview, and simulation of synaptic inputs on the single-neuron cable.
- (f) Ion-channel explorer: NMODL view, activation and inactivation curves, voltage-clamp protocols.
- (g) E-model validation: e-features against reference traces, with pass/fail per feature.
- (i) Brain-region atlas: a region tree from the network's labels and SONATA node sets.
- (r) Import wizards.
- (o) Form-diff integration with `aarnn-experiment` and `aarnn-mcp`. The adapter in `form.rs` becomes a thin conversion.

**M4. Embody, built** (order set by `docs/execplans/beyond-obi.md`, PR #160: this branch is its A2, and its D1 extends `embody.rs` rather than adding a second planner):
- Launch a network into a simulated body (MuJoCo, then Webots) with the Embody form (body, engine, mode, steps, trace interval). Done.
- The robot view and the brain panel sit side by side in lock-step. Done.
- Real Freenove hexapod: armed only on the robot (D2); the GUIs keep it disabled. The bridge is on `feat/freenove-hexapod-bridge`.

**M5. Phase 3:**
- (h) and (h+) Simulation campaigns: scan runner over cluster nodes (local queue or scheduler) with estimated wall time, memory and placement, **cancel**, and campaign-level plots.
- (k) Runs log.
- (s) Result viewers: raster, PSTH, ISI, voltage and replay.
- (m) Analysis panels.
- (l) Build workflows: extract a sub-network, simplify to a depth tier, customise.
- (j) Workspaces.

**M6. Phase 4:** (n) Reports, (q) Logbook, (t) Export bundles, (p) Learn, (u) Glossary.

## Progress

- [x] `2026-12-17 16:30Z` (a) Model library. Desktop: folder scan with the live network listed, facets, detail pane with licence, attribution and provenance, and actions (Analyse, View as A/B, Simulate, Embody). Web: list, rescan and upload. Tests: `library_scan_filter_facets`, `find_morphology_resolves_inside_root_only`, `nmodl_header_units`.
- [x] `2026-12-17 16:30Z` (b) Circuit analytics. Desktop: live (chunked) or snapshot; heatmap for probability, count, mean weight and inhibitory share; group and matrix tables; histograms; E/I; drill-down that links to the Single-neuron tab; auto-refresh. Web: workspace (saved snapshot) or library snapshot, canvas heatmap with tooltips, click-to-drill. Tests: `node_table_and_pathways`, `drill_down_lists_strongest_first`, `columnar_sonata_node_attributes`.
- [x] `2026-12-17 16:30Z` (c) Morphology viewer, desktop and web. Orbit 3D view coloured by section type, with SIZ and junction markers and a legend. Morphometrics, soma position relative to the tree, NeuroM-named measurements by domain, Sholl, A/B compare. Tests: `swc_metrics_from_file`, `canonical_topologies_and_morphometrics`, `neurom_measurements_of_a_y_tree`.
- [x] `2026-12-17 16:30Z` (d) Single-neuron simulation, desktop and web.
  - Generic form with scans, e-code families, holding current and threshold-relative amplitudes.
  - Recording at soma, SIZ and sections.
  - Depth tier from the resource policy.
  - Traces with crosshair, stimulus, f–I, eFEL table and CSV export (web).
  - Tests: `tier0_point_neuron_fires_with_current`, `unipolar_soma_sees_attenuated_spikes`, `auto_tier_follows_depth_and_budget`, `family_waveforms_match_reference_ecodes`, `holding_pulses_and_relative_scaling`, `efeatures_of_regular_train`, `form_scan_expansion_and_validation`.
- [x] `2026-12-17 16:30Z` Proposed-change hook in both GUIs plus the diff endpoint. Test: `form_proposal_diff_and_partial_accept`.
- [x] `2026-12-17 17:30Z` Embody entry point in both GUIs on every network and circuit (library, analytics):
  - body and engine pickers;
  - the label binding check, with clock, digests, transfer and per-channel provenance;
  - acceptance status, with portability "untested";
  - today's launchers;
  - "Launch with this network" disabled and marked as planned.
  - Web route: `POST /api/neuro/embody/check` (use). Test: `embodiment_registry_binding_check_and_provenance`.
- [x] `2026-12-17 22:00Z` M2: rebased onto the stable SONATA API (bcd628a1; again on 9e59f371, PR #166, at 23:30Z). Both GUIs: Convert with a progress bar and cancel; fidelity ladder with an automatic-by-resources toggle and HH shown as "planned" (D1); node set, cell cap and body binding; edge populations and streamed edge statistics; stored morphologies opened in the viewer; `SonataError` kinds as plain messages; the converted network analysed, embodied or imported (desktop, through the import dialog). Test: `sonata_convert_progress_cancel_channels_and_stats`, `body_bound_conversion_matches_the_robot`, `fidelity_ladder_lists_hh_as_planned`.
- [x] `2026-12-17 22:00Z` (f) Ion-channel explorer, desktop and web: from a circuit's cells, a converted network or the library's `.mod` files. Tests: `sonata_convert_progress_cancel_channels_and_stats`, `loose_nmodl_files_index`.
- [x] `2026-12-17 22:00Z` (e) Synaptome: synapse groups in the single-neuron form, placement preview on the morphology, synaptic drive in every tier. Tests: `synapses_place_by_region_and_distance`, `synaptic_drive_excites_and_inhibition_quiets`.
- [x] `2026-12-17 22:00Z` (h) Campaigns: grid and coupled scans as background jobs with progress, cancel, a summary plot, a table, CSV and "open coordinate". Test: `campaign_grid_coupled_run_and_summary`.
- [x] `2026-12-17 22:00Z` (i) Atlas: region tree over the library, subtree filter. Test: `atlas_from_hierarchy_and_from_names`.
- [x] `2026-12-17 22:00Z` Embody launch for MuJoCo and Webots with the co-view, desktop and web; real hexapod disabled (D2). Test: `launch_bindings_plan_refusals_and_trace`.
- [x] `2026-12-17 22:00Z` Propose-with-diff for the campaign and Embody forms (desktop overlay; web `propose(values, "campaign" | "embody")` and the diff routes). Test: `campaign_and_embody_forms_diff`.
- [x] `2026-12-17 23:30Z` Fidelity ladder with each level's estimated ms/step and memory (`fidelity::estimate`) and auto mode's pick, desktop and web (`GET /api/neuro/sonata/fidelity?path=&max_cells=`); depth 4 shown as "planned (HH kinetics)", not selectable. The conversion's body binding (cells behind channels, silent sensors, undriven motors) in the converted result and the Embody check. Import into the app with confirmation and a progress line, never on the interface thread. Tests: `fidelity_ladder_estimates_each_level_for_a_circuit`, `fidelity_ladder_lists_hh_as_planned`, `body_bound_conversion_matches_the_robot`.
- [ ] Per-route body limits after #161 lands on `main`: `upload_limit` on `/api/neuro/library/upload`, `data_limit` on the routes that accept an inline morphology (`morphology`, `morphology/compare`, `simulate`, `synapses/place`, `campaigns`), and a router body-limit test.
- [ ] M3 (g, r), M5 (h+ and the rest) and M6 as above.

## Validation and acceptance

```bash
export CARGO_TARGET_DIR=$HOME/.cache/aarnn-targets/aarnn-neuro-explorer
~/.local/bin/cargo-slot cargo test --lib neuro_explorer        # includes tests_phase2
~/.local/bin/cargo-slot cargo test --bin web_ui -- api_access_requirement router_enforces_service_access router_refuses_unmapped
~/.local/bin/cargo-slot cargo test --test web_ui_browser_compat
~/.local/bin/cargo-slot cargo check --features ui --bin aarnn_rust --bin web_ui
grep -rin openbraininstitute src crates   # no network calls
```

**Scientific references:**
- E-code timings: step on at 250 ms. IDRest 1350 ms, APWaveform 50, IV 3000, FirePattern 3600; each sweep ends 250 ms after the step.
- eFEL conventions: threshold −20 mV, AP begin at dV/dt ≥ 10 mV/ms over 3 samples, first ISI dropped for ISI statistics.
- NeuroM conventions: root branch order 0; bifurcation = exactly two children.
- Passive constants as in the Biology table above.

**Known limits:**
- the cable is passive apart from the SIZ kernel, the somatic spike and the tier-2 active dendrites;
- aspect ratio and circularity are not measured.

## Rollout, compatibility and rollback

- The change is additive: a new tab, new routes and new files.
- The access table is extended. Unmapped routes still require `aarnn:control`.
- The `web_ui` script tag has its own cache-busting query.
- Rollback: revert the branch. No persisted formats change. `LibraryEntry.io` is `#[serde(default)]`.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| Very large circuits | Parallel block scan, chunked live reads, reservoir histograms, a circuit cache of 2 entries for 10 min. SONATA edges stream in chunks of 2^18 rows; conversions save to disk and are referenced by path. |
| Launched processes outliving the app | Process groups, stop on window close and on exit, a step budget on the web. |
| Single-neuron runs too heavy for the web | Semaphore, coordinate cap, budget cap. The auto tier coarsens compartments before it lowers depth. |
| Divergence from the experiment spec | All forms go through `form.rs`. Both GUIs render any schema. |

## Surprises & Discoveries

- 17 Dec. With only the SIZ spiking, a passive multipolar soma attenuated the spike more than the unipolar soma did. The large dendritic load sits at the soma, while the canonical insect arbour is small and the soma is a sealed end on a short fibre.
  - Fixing the SIZ action-potential width alone did not reverse this.
  - The biology does: vertebrate somata carry Na channels and fire a somatic-dendritic spike after the AIS; insect somata are passive.
  - Modelling that reverses the order (test `unipolar_soma_sees_attenuated_spikes`).
- 17 Dec. Hexapod body records carry 38 sensors: the 34 profile channels plus 4 `needs-*` channels. `Binding.sensor_names` lets a network bind only its own channels, so unbound body channels are reported, not treated as errors.
- 17 Dec. The SONATA mapping writes `node_attributes` as columns, and its `layer` is an anatomical layer, not the AARNN hidden layer. The parser accepts rows or columns and reads the hidden layer only from `hidden_layer`.

Owner decisions are D1, D2, D3 and D9 (under Specification authority). This plan's own decisions are numbered E1 onwards so the two never clash.

- **E1 (17 Dec).** No external platform API in `aarnn_rust`; local files only.
  - Source: owner directive.
  - Consequence: the library is a local catalogue; reference data is used only to shape features and tests.
- **E2 (17 Dec).** A somatic-dendritic spike for excitable (vertebrate) somata, threshold 10 mV above the AIS.
  - Evidence: AIS-first initiation (Kole & Stuart 2008); passive insect somata (Gouwens & Wilson 2009).
  - Consequence: soma/SIZ ratios follow topology; tier 0 is unchanged.
- **E3 (17 Dec).** Forms behind an adapter (`form.rs`) until `aarnn-experiment` lands. Assistants propose whole values; GUIs diff and apply only accepted fields.
- **E4 (17 Dec, superseded by E5).** Embody was planned and listed only in phase 1.
- **E5 (17 Dec).** Embody launch reuses the existing processes and their file formats (bindings, contract, arm file, trace) instead of a new bridge; the binding files are written in Rust exactly as `scripts/mujoco_bindings.py` writes them. The co-view reads the body's trace, so robot and brain are shown at the same step by construction.
- **E6 (17 Dec).** The web launches bodies headless in lock-step with a step budget only: no display on the server, and a run always ends by itself.
- **E7 (17 Dec).** Converted circuits are files in `<library>/converted/`, referenced by path: request bodies stay small, the conversion is listed by the library, and the web never holds a converted network in memory.
- **E8 (17 Dec).** Synapses are part of the single-neuron form, so campaigns scan synaptic parameters and the propose hook covers them without another form.

## Outcomes & Retrospective

Phase 1 and phase 2 are in draft PR #162 (desktop and web). Next:
- per-route body limits once #161 lands;
- the HH tier (D1) when its engine runs, then morphological levels 2–3;
- (g) E-model validation, (r) import wizards, (h+) campaigns across nodes.
