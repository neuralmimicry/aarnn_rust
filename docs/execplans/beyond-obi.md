# Beyond OBI: feature parity plus embodiment, hardware and immersion

This ExecPlan is a living document maintained under `.agent/PLANS.md`.
It is a cross-cutting product plan. Each milestone below is owned by the phase plan
named in its row, and it does not replace those phase plans.

## 1. Purpose and observable outcome

The owner's goal, 17 Dec 2026:

> "aarnn_rust vs obi, the aim is for neuralmimicry to be more feature-rich,
> feature-complete, more-immersive than obi and the advantage of embodied neural/robot
> connection environments such as webots, mujoco, unreal etc and connection to a real
> physical freenove hexapod robot".

The Open Brain Institute (OBI) platform lets a customer do five things:
- explore neuron and circuit data;
- build models: ion channel, single neuron, synaptome, circuit;
- simulate them as parameter-scan campaigns;
- analyse the results in notebooks;
- drive all of the above through an AI assistant.

Everything OBI simulates is disembodied. It has no body, no world and no robot, and it does not learn by experience.

**Done looks like this:**
1. Every P1 OBI capability, the parity bar in §6.1, has a native AARNN equivalent in the desktop (egui) and web GUIs. Each equivalent is reachable from MCP and plain-English chat. Each works on AARNN networks and on locally imported files.
2. **Embodiment is a workflow category** next to Build, Simulate and Analyse. A user can:
   - take any network (designed, connectome, imported SONATA, grown);
   - put it in any body in any engine;
   - watch brain and body live in lock-step;
   - swap the engine;
   - move it to the real Freenove hexapod, without retraining.
   Results come with behavioural metrics and a sim-to-real comparison.
3. **Every row of the parity matrix says how AARNN goes beyond OBI**, not just that it matches it.

**OBI rule.** aarnn_rust never calls OBI: no client, no token, no proxy, no downloads. OBI is a feature reference only.
- The OBI journey map behind §6.1 was compiled on 17 Dec 2026 from public sources: the deployed route manifest, OBI's public frontend source and public pages.
- It lives in the session scratchpad and is not committed. Each row's OBI feature name is enough to act on.

## 2. Specification authority and traceability

`docs/specifications/distributed-whole-brain-emulator-v1.1.md` governs. This plan touches these sections:

| Spec section | What it governs here |
|---|---|
| §12 Multiple whole-brains and federation | Many isolated customer networks; the shared brain stays propose-only. |
| §13 Growth, plasticity and topology transactions | Growth stays on; topology class per neuron. |
| §11 Scheduling and heterogeneous resources | Placement on the cluster, Pi 5, GPU and FPAA. |
| §16 Remote management, workstation I/O, security and both user interfaces | All desktop and web work; the real-hardware peripheral gate. |
| §17 Protocols, APIs, storage schemas and configuration | Experiment spec, MCP, Binding. |
| §21 Verification, validation and acceptance | Acceptance below. |

Also binding:
- `docs/specifications/live-neural-visualisation-and-fpv-v1.md` (co-view, FPV);
- `docs/specifications/morphology-and-responsive-simulation.md` (morphology and depth);
- the robot I/O contract in `crates/aarnn-embodiment` (`Binding`, `io_digest`).

Where this plan proposes behaviour the specification does not cover, the item is flagged **[spec gap]** for an ADR before implementation: embodied campaigns, real-robot arming, VR. It must not be built as an undocumented alternative.

## 3. Prerequisites and phase boundary

- **This PR is documentation only. No code changes.**
- Every milestone below needs its owning phase's production gates. The phase-08 `workstation_io` gate is still `[!]`, so real-hardware actuation stays behind the existing peripheral governance (`src/peripheral.rs`). The real-hexapod bridge, being built in parallel on `feat/freenove-hexapod-bridge`, is in flight and ships under its own review.
- **In-flight work this plan builds on** was read with git on 17 Dec, about 16:00Z. Most of it was uncommitted, and none of it was built here, so whether it compiles is **unverified**.

| Branch (worktree) | State 17 Dec | Delivers |
|---|---|---|
| `feat/sonata-import` (`wt/aarnn-sonata-import`) | 1 WIP commit `553e5163` plus uncommitted work (about 36 changed paths) | `crates/aarnn-sonata`:<br>• pure-Rust SONATA reader and lossless store, export with field-by-field `diff`, round trip `check.rs`<br>• selective import (node set, population, sphere, cap)<br>• streaming edge stats<br>• topology inference (multipolar, unipolar, pseudo-unipolar, bipolar, anaxonal) with SIZ and evidence<br>• morphometrics including Sholl<br>• `fidelity.rs` depth×morph choice per `ResourceBudget`<br>• desktop "Import SONATA…" button |
| `feat/neuro-explorer` (`wt/aarnn-neuro-explorer`) | Uncommitted, on top of the SONATA WIP | `src/neuro_explorer/*`; desktop tab "Neuro Explorer" (Library, Analytics, Morphology, SingleNeuron); `/api/neuro/*` routes and `web_ui/neuro-explorer.js`, linked from `index.html` as a surface tab; plan `docs/execplans/neuro-explorer.md`.<br>An **Embody planner** (`embody.rs`) lists bodies from the embodiment registry with engines incl. `FreenoveHexapod` and a count-based I/O fit (`io_fit`). Launching is planned. |
| `feat/agentic-experiments` (`wt/aarnn-agentic`) | Uncommitted, early P1 | `crates/aarnn-experiment` (spec, schema, `Scan<T>` grid or coupled, `EmbodimentEngine` incl. `RealHexapod`); plan `docs/execplans/agentic-experiments.md`.<br>MCP, skills and chat are planned, not written. |
| `fix/nonblocking-quick-wins` (`wt/aarnn-quickwins`) | Uncommitted | Scheduler tick never waits for a permit; lease I/O off the tick with backoff; fair permits; `stepping` flag always reset; opencl-without-cuda build fix. |
| `perf/sim-executor-off-tokio` (`wt/aarnn-exec-offtokio`) | Uncommitted: `src/sim_executor.rs`, `src/tokio_watch.rs`, tests | Simulation steps off tokio workers (audit F01). |
| `fix/transport-limits` | **Does not exist yet** | Planned in the non-blocking audit. |
| `feat/freenove-hexapod-bridge` (`wt/aarnn-hexapod-real`) | Empty at survey time; another agent is starting it | Real Freenove FNK0052 bridge. |

## 4. Scope and explicit non-goals

**Scope**
- the parity matrix (§6.1) and its gap closure;
- six differentiator programmes (§6.2): embodiment hub, real hardware, immersion, closed-loop science, scale, agentic;
- a phased roadmap with PRs, acceptance tests and owner decisions (§8);
- the immersion screen design (§7.4).

**Non-goals**
- Calling, scraping or mirroring OBI services or data.
- Re-implementing OBI's account, billing, course/LTI or admin systems. Accounts, credits and admin belong to the estate's Customers, Billing, NMC and Conductor.
- Claiming biological adequacy from deterministic digests. Every science feature states its reference, units and error measure (`.agent/PLANS.md`, "Validation evidence").
- Simplifying biology to hit parity faster. Growth stays on and depth tiers are a runtime choice, never data loss.
- Unsupervised real-robot actuation, live-brain mutation or production restarts.

## 5. Repository orientation

Root: `/home/pbisaacs/Developer/neuralmimicry/aarnn_rust`. Surveyed at `origin/main` `47c4fd3b`.

| Area | Paths |
|---|---|
| Engine | `src/runner.rs`; `src/aarnn/{dynamics,plasticity,transmission,neuromodulation}.rs`; `src/morphology.rs`; `src/topology.rs`; `src/distributed.rs`; `src/autoscale.rs`; `src/multi_brain.rs`; `src/federation.rs` |
| Desktop GUI | `src/ui.rs`, `src/ui/*` (egui) |
| Web GUI | `src/bin/web_ui.rs`, `src/bin/web_ui/*`, `web_ui/*.{html,js}` |
| Connectome Explorer | `crates/aarnn-explorer`: CLI plus loopback web with tabs Project, Connectome, Activity, GNATs and motifs, Intervention, Comparison, Resilience, Optimisation, Export and evidence, Resources and status.<br>A workspace member but **not** a default member (`Cargo.toml:13`), so it is built separately. |
| AMES | `crates/aarnn-ames` (single-neuron reference, protocols, fidelity evaluator, NSGA-II, FPAA kernels, HIL), `crates/aarnn-ames-web` |
| FPAA | `crates/aarnn-an231` (`pika`), `crates/aarnn-fpaa-orchestrator`, `src/fpaa.rs`, `src/fpaa_link.rs`, `fpaa/` |
| Connectomes | `crates/aarnn-connectome-import` (BANC v888, male CNS v1.0, config-driven extract); `scripts/build_*_network_json.py` (FAFB, C. elegans, …) |
| Embodiment | `crates/aarnn-embodiment` (`aer.rs` `Binding`, `npc.rs`, `acoustics.rs`), `crates/aarnn-embodiment-ffi`<br>`sim/content/embodiments/generated/` (29 body records: `.json`, MJCF `.xml`, `.usda`)<br>`scripts/robot_profiles.py`, `scripts/run_sim.sh` |
| Engines | `adapters/mujoco` (lockstep, `replay.rs`, `npc_actor.rs`, `service.rs`), `adapters/webots`, `webots_world/`<br>`sim/unreal/Source/NmAerBridge`, `sim/unity/Assets/NeuralMimicry`, `sim/isaacsim`, `sim/minecraft`<br>`/sim/webgl` (`web_ui/webgl-*.js`) |
| QA and science scripts | `scripts/qa/*`: `showcase_video.py`, `test_simulator_content.py`, `probe_embodiment_motion.py`, `hexapod_gait_probe.py`, `nao_getup_probe.py`, `complexity_ladder.py`, `growth_learning_nao.py`, `forage_openloop.py`, `npc_teacher_report.py` |
| Design docs | `docs/design/physics-viewers.md` (**states "Nothing here is implemented"**), `docs/execplans/{simulator-content-parity,live-neural-visualisation-and-fpv,rpi5-cluster-viability,fpaa-*}.md`, `docs/distributed-multinetwork-scaling.md` |

## 6. Current state against OBI and the differentiators

### 6.1 Parity matrix

**Status** is for `origin/main`:
- **have**: a user can do it today (GUI, CLI or loopback app);
- **part**: engine pieces, a CLI or a script exist, but the user-facing feature does not, or only covers some cases;
- **miss**: nothing meaningful.

Evidence comes from read-only surveys; paths are repo-relative.

**Other columns:**
- **In flight**: SI = `feat/sonata-import`, NE = `feat/neuro-explorer`, AE = `feat/agentic-experiments`, NB = the non-blocking branches, HB = `feat/freenove-hexapod-bridge`.
- **Surface**: D desktop, W web, M MCP tool, C chat.
- **Priority** follows the OBI journey map: P1 core science, P2 workflow/UX, P3 platform (mostly the estate's).

| # | OBI feature | P | Status on main, with evidence | In flight | Surface | Exceeds OBI by |
|---|---|---|---|---|---|---|
| 1 | Data home: atlas, region tree, species, counts | P1 | part: `ClumpingDesign` species presets `src/config.rs:1169`; region labels in 3D `src/ui.rs` `show_region_labels`. No tree, no atlas. | NE (region facet only) | D W M | Region tree for any biomimicry, invertebrates included; live activity and body I/O painted on regions |
| 2 | Cell composition (m→e type) | P1 | part: `BrainRegionConfig.type_distribution` `src/config.rs:1154`; `scripts/aarnn_biomimicry_metrics.py` `ei_by_region` | NE analytics | D W M | Composition of the *growing* network over time, plus topology class |
| 3 | Typed listings, filters, scope | P1 | part: Explorer `/api/explorer/v1/index`, `/search` (`crates/aarnn-explorer/src/web.rs`) | NE library (facets species/region/type/topology) | D W M | Lists live networks, bodies and trained controllers (`io_digest`), not only files |
| 4 | Circuit browser by scale and lineage | P1 | part: Explorer `derive` writes `derived_from` (`pipeline.rs`) | SI node-set extracts | D W | Lineage continues through growth, training and body bindings, with generation diffs |
| 5 | Detail tabs (overview/analysis/config/related) | P1 | part: Explorer `sourceCard()` provenance (`web/app.js`) | NE | D W | Extra **Embodiment** and **Live** tabs: bodies driven, behaviour scores |
| 6 | Morphology 3D viewer + morphometrics | P1 | part: "Biological Detail View" `src/ui.rs` (grown arbors); SWC is a scaffold only (`aarnn-ames/src/morphology_extractor.rs`) | SI morph/topology; NE 3D viewer with SIZ, compare, NeuroM measures | D W | Topology by biomimicry (unipolar fly SIZ vs multipolar); growth time-lapse; activity on the arbor |
| 7 | EM mesh viewer, skeletonisation | P2 | miss | — | D W | Mesh used as a seed for grown morphology (later) |
| 8 | Ephys NWB viewer + e-features | P1 | miss (AMES `fidelity_evaluator` scores only simulated traces) | NE e-features on simulated traces | D W M | Recorded trace next to the AARNN neuron at a chosen depth tier, and next to an FPAA chip trace |
| 9 | Ion-channel model view | P1 | miss (HH constants only inside AMES `kernel_soma.rs`) | NE NMODL header parse; SI stores NMODL losslessly | D W | Channel → candidate analogue (AN231) circuit through AMES |
| 10 | Build ion channel (HH fit) | P1 | miss | — | D W M | Fit from recordings **and** from measured chip responses (HIL) |
| 11 | Simulate channels under V-clamp | P1 | miss (`hh_run` is current-clamp only) | — | D W M | Same protocol run on digital and FPAA kernels side by side |
| 12 | Build ME-model | P1 | part: AMES `biological_reference` (CLI `ames reference`); `IzhPreset` in the UI | SI topology; NE canonical cells | D W M | Topology-correct cell grown or imported, then fitted; optional FPAA mapping |
| 13 | E-features → e-model optimise → validate | P1 | part: AMES NSGA-II + held-out fidelity (`ames evaluate`), against AARNN references only | — | D W M C | Validation includes embodied behaviour, not only traces |
| 14 | Single-neuron quick sim | P1 | part: Oscilloscope probes `src/ui.rs` (`ProbeKind`); AMES `Protocol::CurrentStep` (CLI) | **NE SingleNeuron** (e-codes, eFEL features, depth tiers 0–2, CSV) | D W M C | Depth tier picked from the compute budget; can run on Pi.Ka hardware |
| 15 | Single-neuron campaign | P1 | part: AMES fixed suites (`stimulus.rs` `build_suite`) | NE form grid ≤256; AE `Scan<T>` | D W M C | Plain-English request → validated scan; distributed execution |
| 16 | Synaptome build | P1 | part: grown synapses `src/morphology.rs`; AMES `CanonicalOptions` | — | D W M | Synapses can be **grown** activity-dependently as well as placed by formula |
| 17 | Synaptome simulation | P1 | part: AMES `Protocol::SynapticDrive` (CLI) | AE stimuli blocks | D W M C | Neuromodulator pulses and live plasticity during the run |
| 18 | Circuit simulation, all scales | P1 | **have**: `src/runner.rs` engine, desktop/web Start, distributed `src/distributed.rs`, imported connectomes | SI imported SONATA runs; NB | D W M C | One distributed engine for many networks, closed-loop with bodies, real time, growth and plasticity on |
| 19 | Neuron sets | P1 | part: Explorer `lesion.rs` `Selection` | SI node sets ($regex, compound); AE neuron_sets incl. `topology_class` | D W M | Select by topology class and by **body part** (motor/sensory channel) |
| 20 | Stimuli, recordings, manipulations | P1 | part: Explorer `tasks.rs` `TaskDef`, `lesion.rs` `Action`; desktop `InputSource` | AE blocks (incl. sensory drive, neuromodulator pulse) | D W M C | World stimuli from a body, NPC-teacher events, reward/punish |
| 21 | Grid/coupled scans + coordinate count | P1 | part: GA (`src/ga.rs`, `run_search.sh`), Explorer Pareto, AMES NSGA-II; no grid/coupled | AE `Scan<T>` grid/coupled | D W M C | Scan across **bodies × engines × environments**; GA/ES beside grid |
| 22 | Generate → estimate → launch → status → logs | P1 | part: Explorer jobs API + Slurm (`jobs.rs`, `slurm.rs`), cost `lesion::cost()`; AMES `resource_estimator.rs` | AE estimate/submit/status; NB | D W M C | Non-blocking, **cancel** (OBI has none), cost in time/memory/placement, Pi 5 and FPAA targets |
| 23 | Results viewers (raster/PSTH/ISI/PCA/Vm/LFP) | P1 | part: rasters (Explorer Activity; desktop; `src/viz.rs`), Vm probes; no PSTH/PCA/LFP | AE analyses (rates, ISI, PSTH, FI/IV) | D W M | **Lock-step brain+body replay**; campaign-level aggregation (OBI shows one simulation at a time) |
| 24 | Circuit analytics (node table, conn. matrix) | P1 | part: Explorer node/synapse tables, GNATs and motifs | **NE Analytics** (pathway matrix, degree/weight/delay, E/I, drill-down) | D W M | Analytics on the *running* network as it learns; GNAT/motif tracking |
| 25 | Circuit 3D viewer | P1 | part: desktop 3D growth view, `VisualizationStage` (`src/visualization.rs`), activity overlay; no colour-by or electrodes | — | D W | Live spikes, growth and body co-view; Unreal viewer and VR (§6.2.3) |
| 26 | Circuit extract | P1 | part: `aarnn-connectome-import extract` (BANC config) | SI node-set/sphere extract | D W M | Extract with body-relevant I/O (e.g. the BANC T1 leg) and bind it to a body |
| 27 | Circuit simplification | P1 | **have** (Explorer only): GNAT-guided `optimise.rs` with locked validation; desktop depth slider | — | D W M | Reduction under a functional contract, and mapping to FPAA |
| 28 | Circuit customise/register | P2 | part: Explorer `derive --interventions` (CLI) | — | D W M | Lesions with sham controls and re-validation |
| 29 | Synapse parameterisation | P2 | part: global STP/AMPA/NMDA/GABA sliders `src/ui.rs`; `extract.rs` `nt_decision` | SI maps conductance and NMDA ratio | D W | Neuromodulated transmission (DA/5-HT gains) per pathway |
| 30 | Electrode array / LFP | P2 | miss | — | D W | Virtual electrodes on an embodied brain during behaviour |
| 31 | EM → circuit | P2 | **have** (CLI): BANC/male CNS `aarnn-connectome-import`, FAFB and C. elegans builders | SI SONATA (MaleCNS) | D W M | Whole-body fly and worm connectomes bound to bodies |
| 32 | Validation reports | P1 | part: Explorer `validate`, AMES verdicts (JSON) | — | D W | Behavioural validation in bodies, plus sim-to-real |
| 33 | Notebooks → analysis panels | P1 | part: Oscilloscope, Explorer views, `aarnn-knowledge-curves` | NE e-features | D W M | Rust-native panels on live and recorded runs; no notebook server needed |
| 34 | Data import wizards | P1 | part: NeuroML/PyNN/NIR/ONNX/TFLite import (`src/ui.rs`, `tools/import_*.py`); no SWC/NWB/mesh | **SI** SONATA + SWC/ASC/H5; NE library upload | D W M | Lossless round trip; imported networks keep growing |
| 35 | Download bundles | P2 | part: `/export?format=neuroml\|pynn\|nir\|onnx\|tflite\|biox6`; Explorer verified bundle | SI SONATA export | D W M | SONATA, NIR and FPAA SPICE/PCB exports carrying evidence |
| 36 | Workflow catalogue | P2 | miss (`examples/catalog.toml` only) | — | D W | Extra categories **Embody**, **Evolve** and **Hardware** |
| 37 | Browse-first input picker | P2 | part: Explorer selection basket | NE forms | D W | One picker also chooses bodies, engines and hardware |
| 38 | "Start workflow" on detail | P2 | part: Explorer "Add to selection", capability box | — | D W | "Embody in…" and "Run on hardware…" actions |
| 39 | Runs / activities | P2 | part: Explorer jobs, FPV jobs, management operations | AE list/status | D W M | Embodied runs, hardware sessions, FPAA jobs and videos in one log |
| 40 | Projects/workspaces, members, roles | P2 | part (strong): `/runtime/workspaces/*`, `src/tenancy.rs`, `central_auth.rs` `service_access` | — | W (D gap) | Tenant isolation; shared brain propose-only; federated brains |
| 41 | Get started / quick access | P2 | part: `examples/catalog.toml`, Explorer `demo`, `ClumpingDesign` presets | — | D W | One-click living demos: fly, hexapod and NAO in worlds |
| 42 | AI assistant + MCP | P2 | miss (`/llm/mirror` drives the network; it is not an assistant) | AE (MCP tools, Gail chat, approvals: planned) | D W M C | Plain-English **embodied** experiments; propose-with-diff; Claude plugin |
| 43 | Reports / showcases | P2 | part: Explorer reports, `scripts/qa/*_report.py`, `showcase_video.py` | — | D W | Auto-reports with brain+body video and preregistered statistics |
| 44 | Research logbook | P2 | miss | — | D W M | Agent-written run journal with embedded live views and video |
| 45 | Learn, tutorials, glossary | P2 | part (weak): `mkdocs.yml` docs | — | D W | Guided tutorials that drive real sims and robots; glossary per biomimicry |
| 46 | Feedback | P3 | miss | — | D W | Routed to Refiner or GitHub |
| 47 | Accounts, credits, billing | P3 | part (delegated): `/login`, `/signup`, OIDC, `/tokens/ledger` | — | W | Estate Customers/Billing (out of scope) |
| 48 | Courses, LTI | P3 | miss | — | — | Out of scope (later: robot labs for education) |
| 49 | Admin console | P3 | part: `/management/*` | — | W | Estate NMC/Conductor (out of scope) |
| 50 | Offline consent for long jobs | P3 | miss (n/a: server-side jobs and service accounts) | — | — | Not needed |

**Counts on `origin/main` (50 rows):**

| | have | part | miss |
|---|---|---|---|
| All rows | 3 (#18, #27, #31) | 35 | 12 |
| The 29 P1 rows | 2 | 23 | 4 (#8–#11: recordings and ion channels) |

- Of the 12 missing rows, #48 and #50 are out of scope by design, and #46 is P3.
- If the in-flight branches land as described, NE, SI and AE turn at least #3, #6, #14 and #24 into "have". **Unverified until they merge.**

### 6.2 Differentiators OBI cannot match

Each programme lists features, what to build on, and honest gaps.

#### 6.2.1 Embodiment hub: any network, any body, any engine, then hardware

**Features**
- **E1 Embody workflow.** Pick a network, a body, an engine, a world and metrics, then run.
  - A **binding check** reports label-matched sensor/motor coverage per device, so a short channel shows up as missing I/O, not a silent hash. This fits the owner's NAO I/O rule.
  - It checks `io_digest`/`model_digest` and the 2 ms clock.
- **E2 Engine swap** mid-session (MuJoCo ⇄ Webots ⇄ Isaac) for the same `Binding`. The brain keeps running, and a "portability certificate" compares behavioural metrics within tolerance.
- **E3 Network × body matrix.** Any network kind (designed, connectome, SONATA import, grown) is bound through the same contract.
  - Connectome motor neurons drive their effectors (BANC `body_part_effector`), never hashed joints.
- **E4 Versioned controller registry.** Trained networks are pinned by digest, together with their body record and `io_digest`.

**Build on**
- `crates/aarnn-embodiment/src/aer.rs` (`Binding::validate`/`selection`: digests, loopback, 2 ms, sensor-name match);
- body records `sim/content/embodiments/generated/*.json` (`io.sensors`, `output_names`, `actuators[].readout`);
- `scripts/robot_profiles.py` (6 trained profiles plus 23 untrained records), `scripts/run_sim.sh --sim …`, `--network-map`;
- `sim/isaacsim/compare_traces.py`;
- NE's uncommitted Embody planner `src/neuro_explorer/embody.rs` (bodies × engines, count-based `io_fit`);
- the hexapod joint contract test `scripts/qa/test_simulator_content.py::test_hexapod_joint_contract_is_mapped_in_all_engines`.

**Gaps (honest)**
- **No network has been shown to move between engines without retraining.** Trained bodies are marked "calibration unvalidated", and C. elegans uses 24 channels in Webots but 48 in MuJoCo.
- **The acceptance matrix has no passes.** `qa/fixtures/lec-crow/CURRENT.md` (generated 23 Oct, so stale) has 224 rows: 0 pass, 24 fail, 56 blocked, 144 not run.
- **The hexapod contract test is static and partial.** It checks Webots proto, Unity and Unreal source text only, not MuJoCo, Isaac, Minecraft, WebGL or runtime. It pins the legacy proto geometry (±0.105/±0.085 m), not the Freenove record geometry.
- **Trained `network_*.json` files are gitignored** and rebuilt by scripts.

#### 6.2.2 Real hardware: Freenove hexapod, NAO, Pi.Ka and FPAA

**Features**
- **H1 Freenove FNK0052 bridge** (in flight, HB). A Raspberry Pi 4 runs servo out (PCA9685/MG996R), HC-SR04, MPU6050 and OV5647 in, over AER1 to the same `Binding` as the twin.
  - Safety: arm/disarm, e-stop, joint limits from the body record, supported-stand mode, session approval. AE models these as `RealHexapod` with per-session human approval.
- **H2 Twin overlay and sim-to-real metrics.** The real robot's IMU and odometry, and the twin's predicted pose, are shown live. The same gait metrics as `scripts/qa/hexapod_gait_probe.py` are reported for both.
- **H3 Hardware console** (desktop and web): connection, battery, servo temperatures and currents if available, arm state, e-stop, recording.
- **H4 Pi.Ka / AN231 FPAA in the loop.** Kernels from AMES run on the chip during an embodied run, such as a CPG rhythm for the hexapod. A chip-versus-digital trace comparison is built in.
- **H5 Real NAO** through NAOqi, behind the peripheral gate. **Owner decision D6.**

**Build on**
- `scripts/embodiment_legacy.py` (`freenove_hexapod_body`), `scripts/hexapod_kinematics.py`, `scripts/build_hexapod_cpg_network_json.py`, `src/config.rs` `from_hint("Freenove Big Hexapod")`;
- the kit spec in `docs/lec-crow-delivery.md`;
- `aer_fabric_bridge/` (libgpiod/spidev backends);
- `crates/aarnn-an231` (`pika serve`, hardware-verified 5–9 Dec per `docs/an231/README.md`), `crates/aarnn-fpaa-orchestrator`, AMES `hardware_in_loop`;
- `src/peripheral.rs`.

**Gaps**
- **No real-robot driver yet.** Grep finds no PCA9685, I2C or NAOqi code.
- **The stock Freenove kit has no joint-angle or foot sensors.** About 24 of the twin's 34 sensory channels would have no real source (owner decision D3). The two SG90 head servos are outside the contract.
- **USB AER (phase 8) is unbuilt.**
- **Distributed FPAA on hardware waits for a crowpi2 window.**

#### 6.2.3 Immersion

**Features**
- **I1 Live brain+body co-view.** The body view (engine stream or physics view) sits beside a brain panel showing:
  - the 3D network with spike glow;
  - region activity;
  - sensory and motor channel strips;
  - neuromodulator gauges (DA, 5-HT, NA, ACh).
  - Lock-step with one clock, and a scrubber for replay. This is the live version of the offline showcase pattern.
- **I2 Unreal (and Unity) as viewers** of MuJoCo/Webots physics over the `nmview` stream (physics-viewers M1+), then VR. **[spec gap: VR]**
- **I3 Interactive worlds.** Place food or obstacles, push toys, steer or spawn an NPC teacher, toggle the day/night cycle. Each is a world intent that the robot senses only through its channels.
- **I4 Sound.** Hear what the robot hears: the acoustics proxy to start with, then Webots fork microphones and speakers.
- **I5 FPV** from the robot's camera, through existing FPV render jobs for recordings and live where the engine allows.

**Build on**
- `scripts/qa/showcase_video.py` (MuJoCo plus `aarnn_rust --ui` lock-step) and `adapters/mujoco/src/replay.rs` (`--neuromod` overlay);
- `web_ui/physics-view.{html,js}` with MuJoCo `service.rs` `/state /model /command`;
- `web_ui/webgl-world.js`, `/aer/stream`, `src/fpv_render_jobs.rs`;
- `sim/unreal/Source/NmAerBridge`, `crates/aarnn-embodiment/src/{npc,acoustics}.rs`, `adapters/mujoco/src/npc_actor.rs`.

**Gaps**
- **The showcase is offline replay only.** `/sim/webgl` shows text spike counts. `live-neural-visualisation-and-fpv.md` M0–M6 are open.
- **`docs/design/physics-viewers.md` is unimplemented**; it estimates 52–80 agent-days.
- **No OpenXR or WebXR.**
- **Users can only place an obstacle voxel today.**
- **Sound has no waveform** and no Webots devices.

#### 6.2.4 Closed-loop science OBI lacks

**Features**
- **S1 Learning by experience as a workflow.** Teacher-gated plasticity: the modulator released by reward or teacher gates three-factor plasticity. Growth is on, structural plasticity only changes existing synapses, and a homeostat is included.
- **S2 Live reward/punish and neuromodulator controls** feed the DA/NA pools. Needs are learned: only innate contact reflexes are wired.
- **S3 Embodied behavioural metrics**, standardised per body:
  - gait: speed, duty factor, stability, falls;
  - foraging: time to food, energy;
  - get-up: from any pose, per the owner's criterion;
  - flight: the fly.
- **S4 Embodied benchmark suite.** Preregistered, multi-seed, with growth on/off, depth tiers, newborn knockout and shuffled-I/O controls.
- **S5 Sim-to-real comparison** for the hexapod (H2).
- **S6 Embodied evolution.** GA/ES across bodies × environments with behavioural fitness, on the cluster.

**Build on**
- `src/aarnn/plasticity.rs`, `src/aarnn/neuromodulation.rs` (pools, `transmission_gain`, reward drive);
- `src/config.rs` `aarnn_modulatory_cells`/`aarnn_matrix_plasticity_rule`, and the test `teacher_gated_plasticity_follows_the_released_modulator`;
- `aer.rs` `Needs`/`Caretaker`;
- `scripts/qa/{probe_embodiment_motion,hexapod_gait_probe,nao_getup_probe,complexity_ladder,growth_learning_nao,forage_openloop}.py`;
- `src/ga.rs`, `run_search.sh`.

**Gaps**
- **The GA fitness is not behavioural**: `ga.rs` counts stable connections.
- **Most learning is open-loop replay** followed by a closed-loop test, with 1–3 seeds.
- **No standard suite and no sim-to-real data.**

#### 6.2.5 Scale

**Features**
- **C1 One distributed engine hosting many isolated customer networks**, placed by the scheduler and visible in the Runs and Live screens.
- **C2 A Pi 5 cluster profile**, shown in the GUI as a placement target with its budget (about 12 GB, 4 cores, 1 GbE).
- **C3 FPAA and GPU offload** chosen per region by the fidelity controller (SI `fidelity.rs` `ResourceBudget{…, gpu, fpaa_units}`), never dropping stored detail.

**Build on**
- `src/distributed.rs`, `autoscale.rs`, `placement*`, `multi_brain.rs`;
- `docs/distributed-multinetwork-scaling.md`, `docs/execplans/rpi5-cluster-viability.md`;
- `crates/nm-gpu`, `src/cl_compute.rs`.

**Gaps**
- **Scaling is limited.** It scales by network count up to about one CPU per network, the n = 4 strong-scaling bound fails, and runs are not bit-identical across shards.
- **The Pi 5 V7 closed-loop criterion has not been run.**
- **The k8s operator is a stub.**
- **The non-blocking audit (F01–F24) is mostly open (NB).**

#### 6.2.6 Agentic

**Features**
- **A1 Plain-English experiments, including embodied ones.** For example: "put the MaleCNS VNC in the MuJoCo fly and measure gait".
  - The request becomes a validated experiment spec, shown as a schema form with an estimate.
  - Nothing runs until a human confirms, and that confirmation binds the estimate digest.
- **A2 MCP tools for embodiment:** `bodies_list`, `engines_list`, `binding_check`, `embody_run`, `engine_swap`, `behaviour_metrics`, `hardware_status` (read-only), and `hardware_arm` (approval-gated, never automatic).
- **A3 Propose-with-diff** on any form. This is OBI's `editstate` pattern, which neuro-explorer already implements for forms.
- **A4 Skills and a Claude plugin** that package AARNN skills plus the MCP server, as OBI's `obi-skills` does.
- **A5 Agent-written run journal (logbook).**

**Build on**
- AE `crates/aarnn-experiment` (`spec.rs` incl. `EmbodimentEngine::{Webots,Mujoco,Unreal,Unity,Isaac,RealHexapod}`, `BehaviourMetric`), with its plan `docs/execplans/agentic-experiments.md` (P1 crate, P1 engine+MCP, P2 chat, P3 embodiment execution);
- NE proposal-diff forms;
- SI typed errors for agents;
- Gail `gail-auto`.

**Gaps**
- **No MCP server, skills or chat on main.**
- **AE has no plugin packaging planned.**
- **Embodiment execution is deferred to AE P3.**

## 7. Architecture and safety constraints

### 7.1 Rules every milestone obeys

- **Non-blocking.** Every feature runs as an async job with progress and cancel. Loading or running any network never pauses another one (owner directives of 7, 15 and 17 Dec). Heavy work uses rayon or the distributed engine.
- **Isolation.**
  - The shared brain stays propose-only, and Gail keeps priority.
  - Customer experiments run on isolated tenant networks.
  - Embodied experiments on the shared NAO never loosen the Gail mirror hold.
- **Biomimicry.**
  - Growth is on for every network.
  - Topology class comes from biomimicry: fly unipolar with the SIZ on the neurite, mammal multipolar.
  - Depth tiers are a runtime choice; stored detail is never downgraded.
  - Connectome motor neurons drive their real effectors.
- **Real-hardware safety** **[spec gap → ADR]**:
  - per-session human approval and an arm/disarm state machine;
  - a hardware e-stop independent of software;
  - joint and velocity limits from the body record, plus a watchdog that disarms on stale AER (more than about 100 ms, to be calibrated);
  - supported-stand mode first.
  - MCP may read hardware state but **cannot arm**. Actuation goes through the `src/peripheral.rs` governance.
- **One contract.** Bodies bind through `Binding` (digests, 2 ms clock, label-matched names). A body that falls short gets more I/O channels; it is never hashed onto a smaller set.
- **One schema per workflow.** Rust structs with `schemars` and OBI-style UI hints (`group`, `group_order`, `ui_element`) drive egui, web forms, MCP and chat from a single definition. AE already does this.

### 7.2 Workflow categories

| Category | Contents |
|---|---|
| Explore | library, region browser, analytics |
| Build | morphology, ME-model, synaptome, ion channel, extract/simplify/customise |
| Simulate | single neuron, synaptome, circuit, campaigns |
| **Embody** | bind, run, swap engine, move to hardware |
| **Evolve** | GA/ES across bodies and environments |
| Analyse | panels, reports |
| **Hardware** | hexapod, NAO, Pi.Ka/FPAA |

### 7.3 Data model additions (proposed)

| Item | What it records |
|---|---|
| Body record | Exists today. |
| Controller | A network digest bound to a body `io_digest`, with its training lineage. |
| Run | Spec, placement, engine, environment seed, artefacts, metrics. |
| Campaign | Many runs with scan coordinates. |
| Hardware session | Operator, approvals, arm events, telemetry. |

All are content-addressed and recorded in the Runs log.

### 7.4 Immersion design: what the user sees

OBI's flow is: page per verb → configure form → generate → launch → view one result file at a time. AARNN keeps that flow, so OBI users feel at home, and adds a live, embodied layer. There are nine screens. Desktop tabs and web routes share names. Every screen has the Assistant dock (right, collapsible) with proposal diffs.

**S1 Home** (`/`, desktop "Home")
- "Living demos" cards, each one click to Live:
  - fly in its arena;
  - hexapod on terrain;
  - NAO in the interactive world;
  - C. elegans foraging.
- Cards for Library, Workflows and Runs.
- A hardware strip shows connected devices, such as "Freenove hexapod: disarmed, battery 7.6 V".
- Compared with OBI: OBI's home shows three static cards (Data, Workflows, Notebooks).

**S2 Library** (`/library/:type`)
- Left rail: biomimicry selector, region tree, facets (species, region, cell type, topology class, body compatibility).
- Grid of networks, bodies, controllers, morphologies, SONATA circuits, recordings and runs.
- A drawer opens the detail view, with tabs Overview, Analysis, Configuration, Lineage, **Embodiment**, **Live**.
- Action menu: Simulate, Embody in…, Extract, Simplify, Export, Run on hardware…, each disabled with a reason when it cannot apply.

**S3 Embody wizard** (`/workflows/embody/new`), seven steps:
1. **Network**: the picker.
2. **Body**: cards with a coverage badge, e.g. "34 sensors / 18 motors: 100 % label-matched", or "24 of 34 sensory channels have no hardware source" for the real hexapod.
3. **Engine**: MuJoCo, Webots, Isaac or Unreal viewer, with a status pill from the acceptance matrix.
4. **World**: habitat, objects, NPC teacher, sound on/off.
5. **Metrics**: gait, foraging, get-up, flight.
6. **Learning**: plasticity on/off, teacher-gated, reward schedule.
7. **Review**: a binding check (digests, 2 ms clock, coverage), an estimate (wall time, memory, placement), and Run.
- A campaign variant scans across bodies, engines, environments and seeds.

**S4 Live co-view** (`/live/:run`)
- Left half: the **body**.
  - The engine view: physics view or engine stream, or FPV from the robot camera.
  - A twin overlay when hardware is attached.
- Right half: the **brain**.
  - 3D network with spike glow; colour by region, type or topology.
  - Region activity bars.
  - Sensory and motor channel strips aligned to the body parts that drive them.
  - DA/5-HT/NA/ACh gauges.
  - A live raster.
- Bottom: a timeline scrubber with event markers (contact, reward, teacher action, fall, engine swap), plus pause/step, speed and record.
- Interaction toolbar:
  - place food or obstacle, push;
  - spawn or steer the NPC teacher;
  - reward or punish;
  - swap engine;
  - **Move to real robot**, which opens the S7 arming dialog.
- Compared with OBI: OBI has no live view; results are files viewed after the job finishes.

**S5 Run results** (`/runs/:id`)
- **Behaviour** tab: trajectories, gait plots, metric cards with CIs.
- **Neural** tab: raster, PSTH, ISI, PCA, Vm, LFP from virtual electrodes, neuromodulator traces.
- **Learning** tab: weight and structure change, growth events, GNAT and motif changes.
- **Replay** in lock-step.
- **Report** generates a page with video and statistics.

**S6 Campaign compare** (`/campaigns/:id`)
- Metric against each scanned dimension, including body and engine; small-multiple rasters.
- A **portability certificate** view: the same controller across engines, with pass/fail by tolerance.
- Compared with OBI: OBI shows one simulation at a time.

**S7 Hardware console** (`/hardware/:device`)
- Connection and latency; battery; per-servo command against estimate.
- Arm/disarm, which needs a fresh approval; a big e-stop; supported-stand toggle; session log.
- Twin divergence plot. Recording to the Runs log.

**S8 Assistant** (dock, plus `/assistant`)
- Chat turns a request into an experiment form.
- Proposed edits show as diffs (Keep / Reject).
- An estimate and Confirm come before anything runs.
- Tool cards are shown, and approval-gated tools display their approval state.
- A journal entry is written for every run.

**S9 Immersive viewer**
- An Unreal (later Unity) viewer subscribes to the `nmview` stream: brain cloud floating beside the robot, controllable camera, later OpenXR VR.
- The web keeps a WebGL fallback.
- **[spec gap: VR]**

## 8. Milestones (phased roadmap)

**General notes:**
- Phases overlap where dependencies allow.
- Every PR pushes once and opens for review; nobody merges their own work unless the owner's merge-on-green rule covers that stream.
- Heavy builds go through `cargo-slot` (at most 2 at once).
- Acceptance tests are bounded and deterministic: fake clocks and recorded fixtures, no sleeps.

### Phase A: land the in-flight foundations

Parity rows #3, #6, #14, #24, #34, plus non-blocking.

**PRs**
- A1 `feat/sonata-import`: lossless SONATA, topology, morphometrics, fidelity.
- A2 `feat/neuro-explorer`: Library, Analytics, Morphology, SingleNeuron and the Embody planner, in desktop and web, with its plan doc.
- A3 `feat/agentic-experiments` P1: crate, engine, MCP.
- A4 non-blocking: `fix/nonblocking-quick-wins`, then `perf/sim-executor-off-tokio`, then the audit's Phase 1 units (per-peer spike queues, versioned heartbeat view, placement off the lock, management actor) and transport limits (no branch yet).

**Acceptance**
- SI round-trip test: SONATA → store → AARNN → store → SONATA, compared field by field.
- MaleCNS cross-check example.
- NE unit tests (18 in `src/neuro_explorer/tests.rs` at survey time).
- A web router access test for `/api/neuro/*` scopes.
- AE schema snapshot plus validation tests.
- Non-blocking: a test where a 330 MB network load does not stall another network's step cadence (p99 within budget).
- F05 lease tests.

**Owner decisions**
- D4: whether the Connectome Explorer UI moves into the main desktop/web shell or stays a separate loopback app.

### Phase B: Explore and Simulate parity (P1)

Parity rows #1, #2, #4, #5, #15, #19–#23, #25, #32, #33, #36–#39.

**PRs**
- B1 region browser and atlases from local files, with a composition panel.
- B2 unified job and campaign runner: Explorer jobs plus AE scans, grid/coupled, estimate, **cancel**, logs.
- B3 results viewers: PSTH, ISI, correlation, PCA; virtual-electrode LFP later in E.
- B4 Runs tab and workflow launcher with categories, a shared picker, and "start workflow" actions that explain why they are disabled.
- B5 campaign-compare plots.
- B6 lineage tree and detail tabs.

**Acceptance**
- A golden fixture network reproduces the expected composition and pathway-matrix numbers.
- Scan expansion counts: grid `N = a × b`; coupled with unequal lengths is rejected.
- A cancel test: a running campaign is cancelled within 1 s and leaves no orphan job.
- Viewer data from a recorded run fixture matches offline numbers in `scripts/aarnn_biomimicry_metrics.py`.

**Owner decisions**
- D5: which atlases and licences to ship, e.g. JRC2018 for the fly and CCF for the mouse, local only.

### Phase C: Build and biophysics parity (P1)

Parity rows #8–#13, #16, #17, #26, #28, #29.

**PRs**
- C1 SWC/ASC/H5 and NWB import, plus the ephys viewer and e-features (eFEL names).
- C2 ion channels: NMODL → executable channel kinetics as a new depth tier, then V-clamp protocols, an activation/inactivation viewer and HH fitting.
- C3 e-model extraction, optimisation and validation using the AMES optimiser and fidelity evaluator against **recorded** data.
- C4 synaptome builder: formula and exclusions, **or** grown synapses; synaptome sim.
- C5 GUI for extract by neuron set and for customise with lesions.
- C6 per-pathway synaptic physiology tables, neuromodulated.

**Acceptance**
- A fixture SWC round trip with morphometrics matching NeuroM reference values within tolerance (reference values to be recorded).
- An NWB fixture parses and its e-features match eFEL reference outputs for one trace.
- A HH channel under V-clamp reproduces published steady-state curves within stated error, with the reference recorded in the PR.
- E-model held-out fidelity passes against AMES `AcceptanceThresholds`.

**Owner decisions**
- **D1 (decided 17 Dec)**: run NMODL/HH kinetics inside AARNN as a new deepest tier. Stored-only channel data is not enough.

### Phase D: Embodiment first-class (differentiator core)

Programmes E1–E4, H1–H3, S3, S5, I1.

**PRs**
- D1 Embody workflow plus a binding/coverage checker in desktop, web and MCP.
- D2 live co-view (S4) for MuJoCo first, then Webots, building on `physics-view.js` and showcase layout.
- D3 engine-swap and portability certificate, with a refreshed `CURRENT.md` produced by a runnable acceptance harness.
- D4 extend the hexapod contract test to MuJoCo, Isaac, Minecraft and WebGL, and to the Freenove geometry. Then update or retire the legacy `HexapodRobot.proto` (D9).
- D5 Freenove bridge (HB, in flight), hardware console (S7) and twin overlay.
- D6 sim-to-real gait metrics.
- D7 versioned controller registry.

**Acceptance**
- The binding check rejects digest, clock and name mismatches; unit tests exist in `aer.rs` style.
- **Portability:** one hexapod controller runs in MuJoCo and Webots, and gait speed and duty factor agree within a tolerance the owner sets.
- **Hardware:** a bench test with legs off the ground. Arm requires approval; e-stop cuts output within the measured latency; a stale-AER watchdog disarms; MCP `hardware_arm` without approval is denied and audited.
- **Sim-to-real:** a 10-cycle walking trial reports real and twin metrics side by side, recorded to the Runs log.

**Owner decisions**
- **D2 (decided 17 Dec)**: arming happens only on the robot itself (local CLI), with a watchdog of about 200 ms. Stand mode comes before floor mode. A physical e-stop button will be added later as hardware.
- **D3 (decided 17 Dec)**: (b) now. Channels with no real source are efference-copy estimates, labelled as estimates. (a) follows as a hardware upgrade: foot switches and servo current sensing. The I/O contract stays identical to the twin's.
- **D9 (decided 17 Dec)**: move the Webots hexapod (and every engine's twin) to Freenove geometry, and update the contract-test pins.
- **D10**: where pinned controllers live (repo LFS, or the qc01 archive).

### Phase E: Immersion and closed-loop science

Programmes I2–I5, S1, S2, S4, S6, plus parity row #30.

**PRs**
- E1 interactive world intents (food, obstacle, push, NPC teacher) in MuJoCo and Webots.
- E2 live reward/punish and neuromodulator controls.
- E3 embodied benchmark suite with preregistration.
- E4 embodied GA/ES on the cluster.
- E5 the `nmview` stream plus a Rust reference viewer, then Unreal as a viewer (physics-viewers M1+).
- E6 sound: the acoustics proxy to the user, then Webots fork devices.
- E7 virtual electrodes and LFP on embodied runs.

**Acceptance**
- A world intent is perceptible only through sensory channels: a test asserts no direct controller write.
- A reward pulse raises the DA pool and gates plasticity, extending `teacher_gated_plasticity_follows_the_released_modulator`.
- A benchmark run publishes ≥5 seeds with growth on and off, shuffled-I/O controls and confidence intervals.
- A GA run over 2 bodies × 2 environments improves fitness over its random baseline at a preregistered threshold.
- The viewer stream replays deterministically from a recorded fixture.

**Owner decisions**
- **D7**: VR target (OpenXR headset) and Unreal viewer scope.
- **D11**: preregistration standard: seeds, statistics, stop rules.

### Phase F: Agentic, reports, logbook, learn (P2 parity and beyond)

Parity rows #41–#45; programmes A1–A5.

**PRs**
- F1 AE P2 chat via Gail (desktop and web panels).
- F2 embodiment MCP tools (A2) and AE P3 embodiment execution.
- F3 skills and Claude plugin packaging.
- F4 the Assistant dock with propose-with-diff on all schema forms.
- F5 auto-reports with video.
- F6 logbook.
- F7 Learn tab with guided tutorials that drive live demos, plus a glossary per biomimicry.
- F8 Home "living demos".

**Acceptance**
- An MCP protocol test covers list, draft, validate, estimate, submit, cancel and results.
- Chat with a mock Gail: a plain-English prompt becomes a valid spec, the user confirms, and the run starts.
- A tool not permitted for chat is refused.
- A report generated from a recorded run contains video, metrics and lineage.

**Owner decisions**
- **D8**: customer exposure of chat and MCP (AE P4, after a security review).
- **D12**: whether estimates show compute time/memory only or map to estate tokens. No payments without review.

### Phase G: Scale and hardware offload

Programmes C1–C3, H4, H5.

**PRs**
- G1 placement view in Runs and Live (cluster, Pi 5, GPU, FPAA).
- G2 FPAA-in-the-loop embodied run (Pi.Ka CPG kernel driving the hexapod).
- G3 Pi 5 V7 closed-loop task on a sharded network.
- G4 real NAO bridge, if D6 is approved.

**Acceptance**
- A chip-versus-digital trace comparison within the AMES fidelity thresholds.
- V7 criteria per `rpi5-cluster-viability.md`.
- No regression on Gail's priority on the shared brain.

**Owner decisions**
- **D6 (decided 17 Dec)**: no physical NAO is available, so NAO stays simulation-only and there is no NAOqi bridge.
- Production flag `NM_NETWORK_THREAD_POOLS`: approved 17 Dec, to be turned on after the #432 rollout settles, one worker first (swarmhpc #439).

## 9. Progress

- [x] `2026-12-17 16:26Z` OBI customer-journey map compiled from public sources (route manifest, public frontend source, public pages). It is not committed; this plan's §6.1 carries the 50 capability rows.
- [x] `2026-12-17 16:30Z` Read-only surveys of `origin/main` `47c4fd3b` (rows 1–25, rows 26–50, differentiators) and of the in-flight worktrees. Key claims re-checked by hand:
  - `Cargo.toml:13` default-members;
  - the hexapod test at `scripts/qa/test_simulator_content.py:93`;
  - `CURRENT.md` 224 rows with 0 pass;
  - the physics-viewers "Nothing here is implemented" line;
  - 29 body records;
  - the Explorer tab list.
- [x] `2026-12-17 16:45Z` This plan written (docs-only PR from branch `docs/beyond-obi`).
- [ ] Owner review of decisions D1–D12 (§14).
- [ ] Phase A PRs land (A1–A4); then re-run the §6.1 audit and update the counts.

## 10. Validation and acceptance

- **Parity is re-audited, not asserted.** After each phase, the §6.1 table is regenerated from repository evidence (paths, routes, tests), and the have/part/miss counts are updated.
- **Each phase's acceptance tests (§8) are required** before its rows may change to "have".
- **Science features** must state reference data, units, parameter provenance, error measure and limitations (`.agent/PLANS.md`).
- **Embodied claims need** preregistered metrics, ≥5 seeds, controls (growth off, shuffled I/O, knockouts) and confidence intervals. One video is a demonstration, not evidence.
- **Hardware claims need** bench logs: arm/disarm, e-stop latency, watchdog trips. Walking trials need recorded telemetry in the Runs log.

## 11. Rollout, compatibility and rollback

- New GUI surfaces ship behind feature flags, default on locally and off in hosted builds until reviewed. Web routes keep the `service_access` scopes (observe/use/control).
- The experiment spec, Binding and controller registry are versioned schemas. Older specs are rejected with a typed error, never silently reinterpreted.
- Real-hardware support is a separate binary/feature, off by default. Rollback means disarm and remove the bridge; the twin is unaffected.
- No production deploys or restarts come from this plan. Rollouts follow the quiet-restart and merge-on-green rules per PR.

## 12. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Scope is very large: 50 rows plus 6 programmes. | Phases are ordered by dependency. Parity first only where the differentiators need it (Library, Runs, campaigns). Explicit non-goals. |
| Cross-engine behaviour differs (ODE, MuJoCo, PhysX, Chaos). | The portability certificate uses behavioural tolerances, never trajectory identity. Failures are reported, not hidden. |
| The real hexapod damages itself or people. | Legs-off-ground bench first; hardware e-stop; watchdog; approval-only arming; MCP cannot arm. |
| Missing proprioception makes sim-to-real comparisons meaningless. | Owner decision D3 comes before any closed-loop real walking claim. |
| The GUI blocks or stalls the shared brain. | Non-blocking work (Phase A) is a prerequisite. Read-only locks one chunk at a time, as NE already does. |
| In-flight branches conflict (`src/ui.rs`, `Cargo.toml`, `web_ui.rs`). | Merge order SI → NE → AE, with rebases noted in each PR. |
| Biological over-claiming. | Every science screen shows depth tier, reference and limitations. |

## 13. Surprises & Discoveries

- **The acceptance matrix has no passes.** `qa/fixtures/lec-crow/CURRENT.md` (generated 23 Oct) records 224 body×engine rows with **0 pass**. The engine-portability story is unproven today.
- **The hexapod contract test is narrower than its name.** `test_hexapod_joint_contract_is_mapped_in_all_engines` is static text checking of Webots, Unity and Unreal sources. It pins the legacy proto geometry, not the Freenove record geometry.
- **The stock Freenove kit cannot supply most of the twin's proprioception.** It lacks joint and foot sensors, so about 24 of 34 channels have no real source.
- **Strong tools sit outside the main UIs.** `crates/aarnn-explorer` already offers lineage, jobs with Slurm, GNAT simplification and evidence bundles, but it is not a default member and not in the main UIs. The cheapest parity gains come from surfacing it (D4).
- **neuro-explorer already started an Embody planner** (`src/neuro_explorer/embody.rs`, uncommitted). Its I/O fit compares channel *counts*. The E1 binding check should extend it to label-matched coverage rather than build a second planner.
- **`fix/transport-limits` does not exist yet.** `feat/freenove-hexapod-bridge` was still empty at 16:45Z.
- **OBI itself lacks job cancel and cross-simulation aggregation.** These are cheap ways to exceed it.

## 14. Decision Log

**Taken here (D-BO-001, 17 Dec)**
- Decision: Embodiment, Evolve and Hardware become workflow categories next to Build, Simulate and Analyse. OBI's configure → generate → launch → results flow is kept, so users can move between the two platforms easily.
- Scope: product structure only. No semantics change.
- Evidence: the OBI journey map, and the owner's 17 Dec goal.

**Owner decisions taken (17 Dec)**

| ID | Decision |
|---|---|
| D1 | Run NMODL/HH channel kinetics as a new deepest tier. |
| D2 | Arm only on the robot (local CLI); watchdog about 200 ms; stand mode before floor; a physical e-stop button later. |
| D3 | Efference-copy estimates now, labelled as such; foot switches and servo current sensing later as hardware; the I/O contract is unchanged. |
| D6 | No physical NAO: NAO stays simulation-only, with no NAOqi bridge. |
| D9 | Move every engine's hexapod twin to Freenove geometry and update the contract-test pins. |

**Pending owner decisions**

| ID | Question |
|---|---|
| D4 | Fold the Connectome Explorer into the main desktop/web shell, or keep it a separate loopback app? |
| D5 | Which atlases (fly, mouse, others) and licences to ship as local files. |
| D7 | VR target and Unreal viewer scope; Unity/Unreal stay viewers (owner, 15 Dec). |
| D8 | When to expose chat and MCP to customers (after the AE P4 security review). |
| D10 | Where pinned trained controllers are stored. |
| D11 | Preregistration standard for embodied benchmarks. |
| D12 | Show estimates as compute time/memory or as estate tokens? No payments without review. |

## 15. Outcomes & Retrospective

Pending. Update this section after Phase A lands and the §6.1 audit is re-run.
