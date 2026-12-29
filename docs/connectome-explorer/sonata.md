# SONATA circuits as AARNN networks

AARNN reads SONATA circuits, the format of the Open Brain Institute (OBI), the Allen Institute (BMTK) and the Blue Brain Project. It reads them from **local files only**: AARNN does not call any OBI service. The features OBI offers on top of the files are rebuilt natively in Rust and the web UI:

- per-node m-type, e-type, region and topology;
- provenance and licence;
- morphometrics;
- per-population edge iteration;
- node-set selection.

The crate `crates/aarnn-sonata` does all the work:

- reading;
- the lossless store;
- the exporter;
- topology inference;
- the ion-channel index;
- the mapping to a native snapshot.

The runtime entry point is `src/sonata.rs`.

## Entry points

| Surface | How |
|---|---|
| CLI | `aarnn-connectome-import sonata <cmd>`, or the crate's own `aarnn-sonata <cmd>` binary. Commands: `inspect`, `import`, `extract`, `export`, `roundtrip`, `stats`, `topology-scan`, `topology`, `channels`. |
| Library | `aarnn_sonata::{inspect, import, map::write_snapshot, check::roundtrip, CircuitStore::export}`. All return `SonataResult<T>`, which carries a typed `SonataError`. |
| Runner | `aarnn_rust::sonata::{convert, convert_confined, Runner::import_sonata}`. `request_from_json` / `request_from_json_in` parse the JSON request. |
| egui | **Import SONATA…** opens a JSON picker. The import runs on a worker thread, then goes to `ImportKind::Sonata`. The fidelity is chosen automatically from `local_budget()`. |
| Web UI | Workspace import with `kind: "sonata"`. It converts on `spawn_blocking` before the runner lease. Paths are confined to `AARNN_SONATA_ROOT`; the import is off when that variable is unset. |

The request JSON for the runtime and the web UI:

```json
{"config_path": "circuit_config.json", "node_set": "MBON", "populations": ["drosophila"],
 "sphere": [x, y, z, r], "max_cells": 2000, "virtual_inputs": true, "morphologies": true,
 "outputs": "node set", "inputs": "node set", "stimulus_weight": 1.0,
 "synapse_weight": 0.05, "max_hidden": 12000, "species": "drosophila",
 "fidelity": {"mode": "auto", "budget": {"target_step_ms": 10, "cores": 4,
              "memory_bytes": 12884901888, "gpu": false, "fpaa_units": 0}},
 "body": {"graph": "hexapod.json", "map": {"hex_s_18_lf_foot": {"node_set": "inputs"}}}}
```

Example commands:

```bash
aarnn-sonata inspect circuit_config.json
aarnn-sonata extract circuit_config.json --node-set MBON --inputs MBON --depth 3 --morph 1 --out mbon.json
aarnn-sonata extract circuit_config.json --body sim/content/embodiments/graphs/hexapod.json --out bound.json
aarnn-sonata roundtrip circuit_config.json --work /tmp/rt
aarnn-sonata stats circuit_config.json --progress
aarnn-sonata channels circuit_config.json --node-set MBON
```

## HDF5: why `hdf5-reader`/`hdf5-writer` (pure Rust)

The importer uses `hdf5-reader` 0.13 and `hdf5-writer` 0.13 (`hdf5-core`), with default features off.

**Why these crates**
- They are pure Rust with no C library, so builds behave the same on x86-64, the Centriq hosts and the Raspberry Pi 5 / CM5 workers, and need no system packages.
- The reader is thread-safe (`Hdf5File` is an `Arc` with internal caches), so populations, edge chunks and morphology containers are read in parallel without a global HDF5 lock.

**Rejected alternative**
- `hdf5`/`hdf5-metno` binds libhdf5. That needs the system library at build and run time, has version-skew problems, and serialises all calls behind libhdf5's global lock unless the library was built thread-safe.

**Costs**
- The writer builds the file in memory. Export of a whole multi-GB circuit therefore needs a streaming writer or a by-reference store (see Gaps).
- The writer cannot emit an empty group.

**Results**
- Streaming reads of the MaleCNS edges (20 GB) peak at 1.5 GB RSS.
- Every public example round-trips bit for bit.

## Lossless store and round trip

`CircuitStore` holds the following, so that export recreates the circuit file by file:

- the configuration (parsed and verbatim text);
- the node sets;
- every HDF5 population: all groups, datasets, attributes, `@library` enumerations and the CSR `indices`;
- the CSV type tables;
- the component JSON;
- the hoc, NeuroML and NMODL text;
- every morphology source in every format present (SWC lines, ASC s-expressions, H5 groups);
- the selection record;
- per-file provenance: size and SHA-256 for every data and component file.

**Encoding**
- Numeric columns are stored as base64 little-endian bytes. Decimal JSON floats would not come back bit-exact: serde_json parses floats fast but not exactly by default.
- Typed morphologies and the channel index are derived views. On load they are rebuilt from their lossless sources (`CircuitStore::from_json`).

**Where the store travels**
- The snapshot embeds the store at `connectome_labels.sonata_store`.
- `Runner` carries `connectome_labels` through `snapshot()` / `import_snapshot_inner` unchanged.

**What the acceptance test checks**
- The chain is: import, then mapping to an AARNN snapshot, then snapshot JSON, then the store, then a SONATA export.
- Two comparisons must both be empty: `snapshot_diff` (the store from the snapshot against the store from the files) and `export_diff` (the exported files read back).
- The runner test also passes the snapshot through two runners' `export_network_json` / `import_network_json`.

**Selections**
- Node set, populations, sphere and `max_cells` re-index node ids.
- They keep only edges between selected cells and rebuild the CSR indices.
- They record the dropped inbound edges in `selection.notes`.

## Mapping (SONATA → AARNN)

| SONATA | AARNN |
|---|---|
| `virtual` population | Sensory neurons (`w_in` from their edges). |
| `biophysical`, `point_process`, `single_compartment`, other neuron types | Hidden cells of one hidden layer (dense runner, ≤ `max_hidden`, default 12 000). |
| `astrocyte`, `vasculature`, glia | Kept in the store; not neurons of the runner (reported). |
| Output node set (`outputs`) | One readout neuron per cell (`w_out` = 1). The circuit's own connections are kept. |
| Input node set (`inputs`) | One stimulus sensory channel per cell (`stimulus_weight` onto that cell), after the virtual inputs. Used to drive circuits without virtual populations (MaleCNS). |
| Body binding (`body`) | The robot's ordered sensory and motor channels become the sensory and output layers (see Embodiment). |
| Chemical edges | Signed weight = sign × Σ(strength × nsyns) / median per-synapse strength × `synapse_weight` (0.05, the explorer's connectome calibration). Pairs are merged; synapse counts are kept. |
| Electrical edges | `w_gap` coupling = 0.6 × g / G_in. G_in comes from `input_resistance`, else 10 nS (the Izhikevich rest conductance in runner units). |
| Sign | Negative strength, else `syn_type_id` < 100, else presynaptic `synapse_class`/`ei`/transmitter, else the edge model name, else the presynaptic cell's majority. |
| STP (`u_syn`, `depression_time`, `facilitation_time`) | Tsodyks–Markram parameters per presynaptic type. |
| `decay_time` | `ampa_tau_ms` / `gaba_tau_ms` per postsynaptic type. |
| `conductance_ratio` | `nmda_ratio` (NMDA share of the excitatory drive). |
| e-type / model | Izhikevich preset by nearest class: cADpyr RS, b* IB, c/d/bNAC FS, IR LTS, thalamic TC. |
| Type | `population.mtype[.etype][.topology]:transmitter`. Cells of a type that differ in topology are split. |
| Species | Inferred from the configuration, metadata and provenance (or `species`). Drosophila → `clumping_design: FruitFly` with the `drosophila` spike-IO profile; C. elegans → `NematodeWorm`; otherwise human (the mammal profile). |
| Positions, regions | Topology node positions; brain-region ellipsoids (2 SD) per `region`. |
| Growth | Always on (`growth_enabled`, `Growth:newborn` type, procedural 3-D growth honouring topology). |
| Neuromodulation | The runner's dopamine/serotonin modulation of bouton → gap → dendrite transmission applies at depth ≥ 1. |
| Dale, synaptic scaling, rewiring | Off on import (the circuit fixes signs and weights). Plasticity is on unless any \|w\| > 1. |

The mapping report sits at `connectome_labels.sonata_mapping`. Per-node columns sit at `connectome_labels.node_attributes`:

- population, node id, role, dense index;
- type, mtype, etype, region, layer;
- synapse class, transmitter, morphology, model type/template;
- topology, its confidence and the initiation-site distance;
- the channel model.

Provenance and licence are in `connectome_labels.licence`.

## Attribute coverage

Fidelity levels (next section): **d** = dynamics depth, **m** = morphological level. *Store* means the value is kept losslessly and reported, not simulated.

| SONATA attribute | AARNN field / store | Level |
|---|---|---|
| `node_id`, population, `node_type_id` + CSV columns, `@library` | `node_index`, labels; rows merged with type tables | all |
| `model_type` | Role (sensory / hidden / not simulated) | d0 |
| `mtype`, `etype` | Type name, Izhikevich preset | d0 |
| `synapse_class`, `ei` | Presynaptic sign, transmitter | d0 |
| `x`, `y`, `z` | Topology positions, region ellipsoids, 3-D growth space | d0 |
| `region`, `layer` | `region_name`, `brain_regions` | d0 |
| `morphology` | `hidden_morphologies`; topology class, neurite root, SIZ | m1 (class at all levels) |
| `rotation_angle_*`, `orientation_*` | Store | m2 (gap) |
| `model_template` | `node_attributes.model_template`, `sonata_channels.models[channel_model]` | d4 (reserved) |
| `threshold_current`, `holding_current` | Per-type report, store | store (gap: not tonic current) |
| `input_resistance` | Gap-junction coupling; per-type report | d0 |
| Point-neuron JSON (`tau_m`, `C_m`, `V_th`, `t_ref`, …) | `izh_refractory_ms` from `t_ref`; rest in store | d0 (partial) |
| Edge `source`/`target` | `w_in`, `w_hh_rec`, `w_gap` | d0 |
| `conductance`, `syn_weight`, `weight`, `gsyn`, `conductance_scale_factor` | Weight magnitude | d0 |
| `nsyns`, `syn_count`, row multiplicity | Strength × count, synapse totals | d0 |
| `syn_type_id` | Sign | d0 |
| `delay` | Per-type delay stats; routes timed by delays | m1 (`use_aarnn_delays`) |
| `u_syn`, `depression_time`, `facilitation_time` | STP per presynaptic type | d1 |
| `decay_time` | AMPA / GABA decay per postsynaptic type | d1 |
| `conductance_ratio` | `nmda_ratio` | d1 |
| `n_rrp_vesicles` | Report, store | store (gap) |
| `afferent_section_*`, `afferent_segment_*`, `efferent_*`, surface/centre positions | Compartment-class report, store | m2 (gap) |
| Edge `dynamics_params`, `model_template` | Sign inference, store | d0 |
| Electrical `conductance` | `w_gap` | d0 |
| Morphology sections, points, diameters, types | Store (lossless), morphometrics, topology inference | m1 (class), m2 (sections, gap) |
| Spines, mitochondria, ER, markers, metadata | Store | m3 (gap) |
| `.mod` (NMODL) | Verbatim + SHA-256; `sonata_channels.mechanisms` (ions, RANGE/GLOBAL, PARAMETER defaults, blocks, VERBATIM flag) | d4 (reserved) |
| hoc e-models, NeuroML cells, Allen fit JSON | Verbatim + SHA-256; `sonata_channels.models` (inserted mechanisms per section list, densities, distance expressions, reversal potentials) | d4 (reserved) |
| `celsius`, `v_init` | `sonata_channels.conditions` (with source) | d4 (reserved) |
| Node sets | Selection, `inputs`/`outputs`/body selectors | all |
| Simulation config (inputs, reports, run) | Store | store (gap: not executed) |
| `provenance.json`, metadata licence | `connectome_labels.licence` | all |

## Neuron topology

Insect neurons are unipolar: the soma hangs off the neurite, and spikes start at an initiation zone on the neurite. Mammalian neurons are multipolar: the dendrites and the axon leave the soma, and the soma is on the signal path. AARNN treats topology as data.

**Classes**

`multipolar`, `unipolar`, `pseudo_unipolar`, `bipolar`, `anaxonal`, `unknown`. Unipolar and pseudo-unipolar cells have `soma_on_path = false`.

**Inference** (`aarnn_sonata::topology`, per morphology, with evidence)
- It counts the stems leaving the soma.
- Untyped soma stubs are ignored. A stub is a stem with less than 10 µm of cable and a reach of less than r_soma + 10 µm.
- A single neurite, or two neurites meeting at a junction, is unipolar. The junction is the neurite root and the spike initiation site (SIZ), with its path distance.
- Three or more neurites is multipolar.
- When typed sections exist, axon/dendrite placement decides bipolar vs multipolar.
- Ties fall to the species default and are labelled as such.

**Runner**
- `NetworkConfig.aarnn_neuron_topology_default` and `aarnn_neuron_topologies` (per type: class, SIZ, junction, confidence, basis).
- Per-species defaults through `NeuronTopology::for_profile`: fly, hexapod and worm are unipolar; human and zebrafish are multipolar.
- With morphology on, `apply_neuron_topology` behaves as follows:
  - unipolar cells grow from a neurite root off the soma, and the SIZ sits there, so routing does not pass through the soma;
  - bipolar cells put their dendrites at the opposite pole;
  - multipolar cells keep the SIZ at the axon hillock.
- Growth builds new cells of the network's class.

**MaleCNS (164 606 cells)**
- 162 766 unipolar (98.9 %) and 1 840 multipolar.
- Unipolar neurites: 1 → 157 059; 2 → 5 594; 0 → 113.
- Mean junction distance 67 µm.
- By soma kind:

  | Soma kind | Unipolar | Multipolar |
  |---|---|---|
  | reconstructed | 137 906 | 1 746 |
  | virtual root | 23 885 | 93 |
  | virtual to-soma | 975 | 1 |

- The scan took 20 s on 8 threads (1.7 GB), against 150 s single-threaded.
- The residual multipolar cells are mostly reconstructions with several real neurites at the soma.

## Resource-aware fidelity ladder

The store keeps everything. The policy (`aarnn_sonata::fidelity`) chooses what runs on two axes.

**Dynamics depth** (`aarnn_layer_depth`)

| Depth | Adds |
|---|---|
| 0 | Bare Izhikevich |
| 1 | Synaptic filters (AMPA/NMDA/GABA), STP, neuromodulated transmission |
| 2 | Adaptive threshold, homeostasis, refractoriness, release modulation |
| 3 | Metabolic state, fatigue |
| **4** | **Reserved for HH:** conductance-based membranes from the circuit's own NMODL mechanisms (`DEPTH_HH`, `DEPTH_HH_EXECUTABLE = false`) |

**Morphological level**

| Level | Meaning | Status |
|---|---|---|
| 0 | Point neurons | Executes |
| 1 | Procedural arbors honouring the topology class, routes timed by circuit delays | Executes |
| 2 | Reconstructed sections, synapses at their afferent section/position | Stored |
| 3 | Sub-cellular: spines, organelles, channel densities | Stored |

**How the level is chosen**
- `FidelityRequest::Auto { budget }` takes the deepest executable pair whose estimated ms/step and memory fit the `ResourceBudget`. The budget covers target step time, cores, memory, a GPU (used only when bit-exact; Gail keeps priority) and FPAA units.
- It never goes below depth 1 (learning, adaptation and growth stay on) when anything at depth ≥ 1 fits.
- The default budget is one Raspberry Pi 5 worker: 12 GB, 4 cores, 10 ms steps.
- `Fixed { depth, morph }` forces the levels.
- The choice reports `deepest_available` and `minimum_learning`.

**The HH slot**
- A circuit with channel models (`CircuitSize.channel_cells > 0`) reports `deepest_available = (4, …)`.
- A request for depth 4 runs 3 and says why.
- The HH engine (NMODL → typed mechanism IR → Rust kernels, voltage-clamp validated) plugs in by:
  - setting `DEPTH_HH_EXECUTABLE`;
  - giving `estimate` its cost;
  - reading `sonata_channels`.

Measured costs at both ends of the ladder, release build on the laptop (`runner_step_bench`, 20 Hz Bernoulli drive):

| Network | Level | Load | ms/step (500 steps) | Peak RSS |
|---|---|---|---|---|
| Allen 300_cells (300 hidden + 100 virtual, 45 677 connections) | depth 0 / morph 0 | 573 s | mean 2.03, p50 1.61, p95 4.61, max 18.0 | 120 MB |
| Allen 300_cells | depth 3 / morph 1 | 583 s | regular steps 6.7–24 (mean 15.3); each morphology evolve 155–227 s (growth movement 127 s, grid energy 31 s, contact detection) | 120 MB |
| MaleCNS MBON (97 hidden + 97 stimulus, 1 702 connections) | depth 0 / morph 0 | 3.9–4.1 s | mean 1.21, p50 0.94, p95 3.06, max 6.3 | 259 MB |
| MaleCNS MBON | depth 3 / morph 1 | 3.9 s | mean 586, p50 1.32, p95 6 328, max 9 906; evolve in 62 of 500 steps, ~4.7 s each (contact detection 89 % of it) | 258 MB |

What the measurements show:
- **Conditions.** Laptop, 16 Rayon threads, release build, load average about 24 from other builds. Absolute times are pessimistic; the ratios hold.
- **Dynamics depth is cheap.** Between the two ends, a regular step costs 1–6× more. The difference is dominated by synaptic filtering and active dendrites.
- **Morph 1 costs the episodic evolve, not the step.** Morphology evolution runs about one step in eight. Over 500 steps it amortises to ~0.35–0.5 ms per connection per step, and runs largely on one core. The 300_cells d3/m1 run was stopped after 18 steps; two evolves took 382 s between them.
- **The estimator now uses those numbers.** `fidelity::estimate` charges morph ≥ 1 at 0.4 ms per connection per step, serial. On the default Pi 5 budget (10 ms steps), morph 1 is chosen only for circuits of a few tens of connections, and larger circuits keep full dynamics at morph 0. Before this calibration the model charged 6 ns per connection and picked morph 1 for circuits it could not run in real time.
- **Load time is spent in the runner, not the importer.** The SONATA conversion of 300_cells takes 1.3 s, including writing the 19 MB snapshot (0.34 s to import). Selecting the MBON subset from the whole MaleCNS circuit took 57 s in this run (12–174 s depending on the page cache, see Validation). The 573 s is `Runner::import_snapshot`, which rebuilds point-neuron anatomy (`reconstruct_point_only_import`) single-threaded when the snapshot has no stored reconstruction. Bisection ruled out the SONATA store, regions, species profile, sensory types and growth. This path predates SONATA; it runs under the network lease in the web UI (see Gaps).

## Ion-channel index (input to the HH tier)

`CircuitStore.channels` (`aarnn_sonata::channels::ChannelIndex`, schema `aarnn-sonata-channels-v1`) is derived from the verbatim sources without further I/O. The snapshot carries it at `connectome_labels.sonata_channels`. The per-cell link is `node_attributes.channel_model`, an index into `models`.

**Mechanisms** (from `.mod` files)
- name and kind (density / point process / artificial cell);
- file and SHA-256;
- USEION read/write/valence and nonspecific currents;
- RANGE and GLOBAL variables;
- PARAMETER defaults with units;
- blocks present, and whether the file embeds VERBATIM C code.

**Models** (per `model_template` plus dynamics file)
- format: hoc, nml, allen_json or nrn_builtin;
- sources with SHA-256;
- mechanisms inserted per section list;
- parameters per section list, with mechanism and unit (densities, `cm`, `Ra`);
- distance-dependent expressions, where `x` is the path distance in µm;
- reversal potentials;
- `celsius` and `v_init`;
- hoc procedures it does not interpret (e.g. `replace_axon`);
- inserted mechanisms the circuit does not define;
- cells per population.

**Conditions:** `celsius` and `v_init`, each with its source (simulation config or model).

**What is preserved**
- **MaleCNS NEURON-v0.** All 5 `mod/` files, hashed:
  - `NaT_fly`, `Kdr_fly`, `KA_fly` (density; na/k);
  - `ProbAMPANMDA_EMS`, `ProbGABAAB_EMS` (point processes with VERBATIM).

  All 4 `emodels/hoc/` templates, `fly_ais_stub` and `_d2/_d4/_d8`:
  - `insert pas` on `all`; `NaT_fly`, `Kdr_fly`, `KA_fly` on `axonal`;
  - `cm`, `Ra`, `g_pas`, `e_pas`, `gbar_*`, `ena`, `ek` per list;
  - the AIS stub built by `replace_axon`, recorded as an uninterpreted procedure.

  No temperature is given anywhere in the circuit. None of its `.mod` files reads `celsius`, so this does not change their kinetics (reported as a gap).
- **hipp_ca1_10.** 6 BluePyOpt templates, each with:
  - inserts on 5 section lists;
  - 41 parameters and 5 distance expressions;
  - 6 reversal potentials;
  - `celsius` 34 and `v_init` −70.

  The fixture ships no `.mod`. The inserted mechanisms (`cacum`, `cagk`, `cal`, `can`, `cat`, `hd`, `kad`, …) are listed as missing.
- **nbs1 L5TPC.** `cADpyr_L5TPC` has 44 parameters, 4 expressions, `celsius` 34 and `v_init` −80. There are no `.mod` files, and the templates of the virtual (external) cells are not indexed because they never run.
- **Allen.** NeuroML cells: channel densities, capacitance, resistivity and `erev` per segment group. `ionChannel` definitions and the BMTK mechanisms are not in the downloads (missing).

## Embodiment: binding a circuit to a robot body

`MapOptions.body` (`aarnn_sonata::body::BodyBinding`; CLI `--body`; request `"body"`) maps a circuit onto a robot profile's channels. The profile can be any embodiment graph in `sim/content/embodiments/graphs/*.json` (hexapod, drosophila_banc, drosophila_fafb, celegans, …).

**Labels**
- The ordered labels are the graph's `io.neural_sensory_names` / `io.neural_output_names`, or else its sensor and output names (the worm's muscle names). These are the names `scripts/mujoco_bindings.py` compares before attaching a network.
- The snapshot gets exactly those channels, in that order, with those labels and counts, so the bridge accepts it without resizing.

**Matching each label to cells**
- An explicit selector in `map`: `node_set`, `attribute` + `values`, `where` (attribute → accepted values, every condition must hold), `nodes` (`"pop:id"`, the circuit's node ids, also in a selection whose store renumbers them), or an intersection of these.
- A channel listed in a `virtual_populations` entry (`name`, `reason`, `channels`, optional `targets` selector): a sensory channel with no counterpart cells in the circuit. Without `targets` it projects onto nothing; with them it reaches those real cells at `stimulus_weight`, reported as a virtual projection, not connectome data.
- Otherwise the first `match_attributes` annotation equal to the label. The defaults are `root_id`, `body_id`, `bodyId`, `flywire_id`, `neuron_id`, `name`, `cell_type`, `mtype`, compared exactly, 64-bit ids included.

**Wiring**
- Virtual cells feed the channels they are bound to. Unbound virtual cells leave the network and are reported.
- Hidden cells bound to a sensory channel receive it at `stimulus_weight`.
- Each motor output reads its bound hidden cells at `output_weight`.
- Unmatched channels are still created, so the counts agree, and they are listed.

**Report:** `sonata_mapping.body_binding` gives matched, virtual and unmatched channels per direction, the basis of each match, unbound virtual cells, coverage per channel group (`groups`: channels, matched, virtual, unmatched, cells) and the virtual populations with their reasons.

**Tests**
- The fixture bound to the hexapod's 34 sensory and 18 motor channels round-trips losslessly.
- In the runner, the bound network takes the hexapod layout, and the foot channel drives hidden activity.

**MaleCNS → MuJoCo fly**

The MaleCNS nodes carry these annotations:

- `flow` (afferent / efferent / intrinsic);
- `super_class`, `cell_class`, `cell_sub_class`, `cell_type`;
- `entry_nerve`, `exit_nerve`, `receptor_type`;
- `soma_neuromere`, `side` / `root_side`;
- `manc_type` / `manc_body_id`, `flywire_type`, `hemibrain_type`.

There are also node sets: `vnc_motor`, `leg`, `wing`, `haltere`, `neck`, `fl`/`ml`/`hl`, `gustatory`, `mechanosensory`.

A binding therefore selects:

- sensory channels by afferent `cell_class` / `receptor_type` / `entry_nerve` and side;
- motor outputs by efferent leg motor neurons (`exit_nerve` + `cell_sub_class` + `side`).

**The fly binding** (`aarnn-connectome-import sonata-fly-binding`; results, tables and commands in `docs/research/malecns-fly-binding-2026-12-17/`)
- Outputs (`--outputs joint`): each of the body's 48 output channels is bound to the leg motor neurons whose muscle turns that channel's actuator joint in its readout direction. The muscle comes from the MANC cell type (`fly_motor.rs`), the leg from `cell_sub_class` and the side from `side`. 302 leg MNs bind 44 channels; middle- and hind-leg tarsus levation has no typed MN. The body's output labels (BANC root ids of a legacy network) then name channels only. `--outputs identity` binds each label to its male CNS counterpart by type instead (44 of 48).
- Inputs: Johnston's organ auditory afferents (acoustic), leg bristle afferents (touch), haltere afferents (gyroscope) and JO-C/E wind/gravity afferents (accelerometer), dealt so that each afferent feeds one channel. The eye (no R1–R6 in the male CNS) and the range finder are virtual sensory populations with no projection.
- Subset: the bound cells plus premotor cells (most synapses onto the bound MNs) and sensory targets, 12,000 cells, from one streaming pass over the edges.
- A short closed-loop MuJoCo run shows the motor output moving the joints (see the research README).

## Non-blocking and parallel

**Off the runner's path**
- Import and conversion run on worker threads: `spawn_blocking` in the web runtime, `std::thread` in egui.
- No runner lock is held during I/O. The snapshot JSON is imported under the lock afterwards.

**Inside the import (rayon, bounded memory)**
- Node populations are read in parallel.
- Edge candidate scans run in parallel, with capture per edge population.
- The base and group columns of each edge chunk are decoded in parallel.
- Morphologies are read in parallel from containers opened once, with an atomic progress counter.
- Topology scans use `try_fold` / `try_reduce` with one morphology per worker.
- Typed morphologies are re-derived in parallel.

**Control:** `Hooks { progress, cancel }` gives progress callbacks and cooperative cancellation (`ErrorKind::Cancelled`).

**Errors**

`SonataError { kind, message, path, context, hint, retryable }`. The kinds are `not_found`, `io` (retryable), `not_sonata`, `invalid_config`, `hdf5`, `invalid_data`, `node_set_not_found`, `invalid_node_set`, `population_not_found`, `empty_selection`, `too_large`, `cancelled`, `outside_root`, `disabled`, `unsupported` and `internal`.

The web UI maps kinds to HTTP statuses:

| Kinds | Status |
|---|---|
| `not_found`, `node_set_not_found`, `population_not_found` | 404 |
| `outside_root` | 403 |
| `disabled` | 503 |
| `too_large` | 413 |
| `internal`, `io` | 500 |
| Everything else | 422 |

The body is `{"error", "sonata": {...}}`, with the server path removed.

## Validation

### Public examples (all round-trip identically: `snapshot_diff` and `export_diff` empty)

Downloaded to an isolated directory outside the repository and never committed. Round trip at depth 3 / morph 1 on qc01.

| Dataset | Nodes | Edge rows | Sensory | Hidden | Synapses | Morphologies | Snapshot |
|---|---|---|---|---|---|---|---|
| Allen 9_cells | 29 | 1 289 | 20 | 9 | 1 289 | 3 SWC | 1.2 MB |
| Allen 300_cells | 400 | 150 295 | 100 | 300 | 150 295 | 5 SWC | 19 MB |
| Allen 300_intfire | 420 | 87 720 | 120 | 300 | 832 200 (nsyns) | – | 5.9 MB |
| Allen 300_pointneurons | 400 | 48 432 | 100 | 300 | 48 432 | – | 4.5 MB |
| Allen layer4_sample | 9 449 | 320 680 | 9 000 | 449 | 320 680 | 5 SWC | 34 MB |
| OBI hipp_ca1_10 | 12 055 | 22 388 | 12 045 | 10 | 22 388 | – | 12 MB |
| OBI nbs1 L5TPC (h5 container) | 909 | 4 850 | 908 | 1 | 4 850 | 1 H5 (15 402 pts) | 3.5 MB |
| OBI nbs1 L5TPC (h5 dir / asc / swc) | 909 | 4 850 | 908 | 1 | 4 850 | 1 H5 / ASC / SWC | 3.5 / 5.2 / 4.6 MB |
| OBI snap_tests | 7 | 8 | 0 | 7 | 8 | SWC/ASC/H5 | 54 kB |

**Activity.** Imported networks spike under drive. The drive was 20 Hz Bernoulli on every sensory or stimulus channel, at the imported weights, growth on, 500 steps after 50 warm-up steps (`runner_step_bench`):

| Network | Level | Hidden spikes | Mean hidden rate |
|---|---|---|---|
| Allen 300_cells | depth 0 / morph 0 | 23 685 | 157.9 Hz |
| MaleCNS MBON (`--inputs MBON`) | depth 0 / morph 0 | 7 466 | 153.9 Hz |
| MaleCNS MBON (`--inputs MBON`) | depth 3 / morph 1 | 8 309 | 171.3 Hz |

- These rates come from unstructured drive on every channel at once, not a physiological stimulus. They show the imported wiring conducts; they are not a fit to recorded rates.
- The tests also check activity:
  - the fixture network spikes in 400 driven steps, then survives export and re-import into a second runner field by field;
  - in the body-bound hexapod network, driving a single foot channel produces hidden spikes.

### MaleCNS v1.0 (OBI NEURON circuit, CC BY 4.0, local copy on qc01)

**`inspect`** (0.35 s) matches OBI's `circuit-metrics_nrn.json` exactly:

- 1 biophysical population, `drosophila`: 164 606 nodes, 71 columns plus 3 dynamics parameters;
- 1 chemical edge population: 124 009 421 rows, 34 columns, both CSR indices;
- 181 node sets, the same as `nodesets_nrn.json`.

**`stats`** streamed 20 GB in 11 min 38 s at 1.5 GB RSS:

- 124 009 421 synapses and 25 558 571 connections (Σ 1/`syn_count` per pair);
- E/I 76 805 458 / 47 203 963;
- `syn_type_id`: 100 → 71 562 321; 0 → 25 647 464; 1 → 21 556 499; 101 → 5 243 137;
- mean delay 1.3411 ms;
- `u_syn` 1, depression 0.025 ms, facilitation 0, `n_rrp` 1, conductance 0.1 nS, reversal 0 / −70 mV.

All of these equal OBI's `provenance.json`.

**Cross-check against the Janelia release feathers** (`examples/sonata_malecns_xcheck.rs`, 38 s, 159 MB)
- The 164 606 nodes are exactly Janelia's traced neurons with a super class. There are no set differences.
- `cell_type` and `super_class` agree for 100 % of nodes.
- The consensus, predicted and known transmitters agree for all 164 440 bodies present in the NT table; 166 are absent from it.
- Janelia's minconf-0.5 weights inside the circuit give 25 558 671 connections and 124 009 893 synapses. The excess of exactly 100 connections / 472 synapses is the autapses, which OBI drops. That is an expected transformation, not an import error.
- Sampled sugar neurons match in/out weights and 300/300 partner weights. The one exception differs by its autapse.
- E/I totals differ from Janelia's consensus NT because OBI derives `syn_type_id` from `synapse_class`. OBI treats glutamate as inhibitory and histamine, dopamine, 5-HT and octopamine as excitatory type 101. 1 192 cells have no class.

**MBON subset** (`--node-set MBON --depth 3 --morph 1`, 174 s cold / 12 s warm, 1.4 GB)

- 97 cells (96 unipolar, 1 multipolar);
- 26 258 synapses and 1 605 recurrent connections;
- 681 022 inbound edges from unselected cells were recorded and left out;
- the snapshot is 62 MB.

With `--inputs MBON` each cell gets a stimulus channel (97 sensory).

## Gaps

1. **Whole-circuit simulation.**
   - The dense runner holds about 12 000 cells, and MaleCNS has 164 606. Subsets (node sets, sphere, `max_cells`) run today.
   - The whole circuit needs the sparse backend (D-SW-003).
2. **Whole-circuit store and export.**
   - `hdf5-writer` builds files in memory, so whole MaleCNS-scale stores need a by-reference store mode.
   - That mode would keep file hashes and rows by range instead of copies, plus a streaming writer.
   - Subset stores are complete.
3. **Not simulated yet** (stored and reported):
   - per-connection delays at morph 0;
   - per-synapse STP spread (per type in the runner);
   - `n_rrp_vesicles`;
   - holding and threshold currents as tonic drive;
   - afferent section placement and reconstructed sections (morph 2);
   - spines and organelles (morph 3);
   - simulation-config inputs and reports;
   - conductance-based kinetics (depth 4, reserved for the HH engine).
4. **Channel data the circuits do not ship.**
   - hipp_ca1, nbs1 and the Allen examples ship no `.mod` / NeuroML channel definitions.
   - MaleCNS gives no temperature.
   - OBI's synapse mods use VERBATIM C, so their kernels need porting by hand.
5. **Sign convention.** MaleCNS signs follow OBI's `synapse_class` (glutamate inhibitory). AARNN keeps them as published and records the transmitter per cell.
6. **MaleCNS STP.** `u_syn` = 1 with depression 0.025 ms: effectively no STP, as published.
7. **Topology heuristics.**
   - The stub threshold is 10 µm of cable and r_soma + 10 µm of reach.
   - 1 840 MaleCNS cells remain multipolar; some may be reconstruction artefacts at the soma.
8. **Embodiment.** The MaleCNS → fly-body binding covers 44 of 48 motor channels and the 16 senses with afferents; the eye and range finder are virtual. Behaviour has not been tuned (see Embodiment).
9. **Runner import time.**
   - `Runner::import_snapshot` rebuilds point-neuron anatomy single-threaded when a snapshot carries no reconstruction: 573 s for 300_cells, about 4 s for MBON.
   - In the web UI this runs under the network lease, so it blocks that network until the import finishes.
   - Fix in a follow-up: build the anatomy off-lock and in parallel, or store it in the SONATA snapshot.
   - This predates SONATA, but SONATA circuits are the first large point-neuron imports to hit it.
10. **Cost model calibration.**
    - `fidelity::estimate` is calibrated on two circuits on one loaded x86 laptop.
    - Morphology evolution cost is charged as an amortised average, but it really arrives in multi-second bursts. A real-time loop sees the bursts.
    - Recalibrate on Pi 5 (dpslot) and Centriq workers.
11. **AIS variants in MaleCNS templates.**
    - The four templates `fly_ais_stub`, `_d2`, `_d4`, `_d8` differ only in the AIS diameter set inside `replace_axon` (`D1 = D2 = 1/2/4/8`).
    - That diameter is kept verbatim in the hoc source but not parsed into a parameter.
