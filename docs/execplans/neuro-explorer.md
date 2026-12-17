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

Observable outcome of phase 1 (this branch):

- Desktop: a **Neuro Explorer** tab with four sub-tabs: Model library,
  Circuit analytics, Morphology viewer and Single-neuron simulation.
- Web: a **Neuro Explorer** surface tab with the same four views, served by
  `/api/neuro/*`.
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
| (h) | Simulation campaigns (h+: runner with cancel and campaign plots) | 3 |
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
| — | **Embody** (put a network in a body; beyond the reference platforms) | 1 hook, 2–3 build |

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
- Reference material (owner-local, read only, not in the repository):
  - the feature catalogue and site journey under `~/.cache/obi-data/obi-survey-20261217/features/`, used for the order, form layout and field names;
  - the single-neuron e-code reference runs (`credits-runs/`), which gave the e-code timings.

## Prerequisites and phase boundary

- Stacked on `feat/sonata-import` (553e5163): `crates/aarnn-sonata` provides the following, used directly:
  - SWC, ASC and H5 morphology parsing;
  - topology inference with the spike-initiation zone (`aarnn_sonata::topology`);
  - circuit inspection (`aarnn_sonata::inspect`).
- `aarnn-sonata` is added as a dependency of the root crate. The SONATA branch adds it as well, so the two must reconcile when they merge.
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

Non-goals for phase 1:
- launching a network into a body;
- the lock-step robot view;
- campaigns across cluster nodes;
- e-model optimisation;
- ion-channel fitting;
- importing SONATA from the explorer. The importer UI belongs to the SONATA branch.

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

**Desktop:**
- `src/ui/neuro_explorer.rs` holds the tab. It has a `Job` helper: a worker thread with a channel, a cancel flag and `catch_unwind`.
- `src/ui.rs` holds the tab flag, the selectable label and the central-panel hook.

**Web:**
- `src/bin/web_ui/neuro_explorer.rs` holds the routes; `src/bin/web_ui.rs` merges them, maps access levels and serves `/neuro-explorer.js`.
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
- For the real Freenove hexapod, the source of each sensor is provisional until the bridge publishes its channel map (owner decision D3):

  | Sensor | Source |
  |---|---|
  | Joint angles | estimated |
  | Foot contacts | unavailable |
  | MPU6050 accelerometer and gyroscope | real |
  | OV5647 camera | real |
  | HC-SR04 ultrasonic | real |

  That is 24 of the 34 legacy channels estimated or unavailable.
- Both GUIs show the summary, the problems, coverage counts by provenance, and every channel.
- The check never claims portability. The acceptance matrix has no passing body × engine row, so every engine is "untested" until a portability check exists (beyond-OBI E2/D3).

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

**M2. Rebase onto the stable SONATA API** (once `feat/sonata-import` merges):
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
- Launch a network into a body on the chosen engine. The I/O projection is proposed from the fit and edited as a form.
- The network views and the robot view sit side by side in lock-step, as in the fly showcase.
- Real Freenove hexapod through the bridge on `feat/freenove-hexapod-bridge`.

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
- [ ] M2: rebase onto the stable SONATA API (progress and cancel, fidelity slider, streamed edge statistics).
- [ ] M3 to M6 as above.

## Validation and acceptance

```bash
export CARGO_TARGET_DIR=$HOME/.cache/aarnn-targets/aarnn-neuro-explorer
~/.local/bin/cargo-slot cargo test --lib neuro_explorer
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
| Very large circuits | Parallel block scan, chunked live reads, reservoir histograms, a circuit cache of 2 entries for 10 min. Streamed SONATA statistics come in M2. |
| Single-neuron runs too heavy for the web | Semaphore, coordinate cap, budget cap. The auto tier coarsens compartments before it lowers depth. |
| Divergence from the experiment spec | All forms go through `form.rs`. Both GUIs render any schema. |

## Surprises & Discoveries

- 17 Dec. With only the SIZ spiking, a passive multipolar soma attenuated the spike more than the unipolar soma did. The large dendritic load sits at the soma, while the canonical insect arbour is small and the soma is a sealed end on a short fibre.
  - Fixing the SIZ action-potential width alone did not reverse this.
  - The biology does: vertebrate somata carry Na channels and fire a somatic-dendritic spike after the AIS; insect somata are passive.
  - Modelling that reverses the order (test `unipolar_soma_sees_attenuated_spikes`).
- 17 Dec. Hexapod body records carry 38 sensors: the 34 profile channels plus 4 `needs-*` channels. `Binding.sensor_names` lets a network bind only its own channels, so unbound body channels are reported, not treated as errors.
- 17 Dec. The SONATA mapping writes `node_attributes` as columns, and its `layer` is an anatomical layer, not the AARNN hidden layer. The parser accepts rows or columns and reads the hidden layer only from `hidden_layer`.

## Decision Log

- **D1 (17 Dec).** No external platform API in `aarnn_rust`; local files only.
  - Source: owner directive.
  - Consequence: the library is a local catalogue; reference data is used only to shape features and tests.
- **D2 (17 Dec).** A somatic-dendritic spike for excitable (vertebrate) somata, threshold 10 mV above the AIS.
  - Evidence: AIS-first initiation (Kole & Stuart 2008); passive insect somata (Gouwens & Wilson 2009).
  - Consequence: soma/SIZ ratios follow topology; tier 0 is unchanged.
- **D3 (17 Dec).** Forms behind an adapter (`form.rs`) until `aarnn-experiment` lands. Assistants propose whole values; GUIs diff and apply only accepted fields.
- **D4 (17 Dec).** Embody is planned and listed only, not launched, in phase 1.
  - Today's per-engine launchers run each body's own network and are shown as such.
  - Launching an arbitrary network waits for the I/O projection editor and the lock-step view (M4).

## Outcomes & Retrospective

Phase 1 is delivered as a draft PR (desktop and web, a–d plus hooks). Next:
- M2: SONATA progress, cancel and fidelity;
- M4: Embody launch with the lock-step robot view.
