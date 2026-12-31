# BANC leg-circuit extract (first real-connectome test)

This document records the explorer's first real connectome: a circuit-scale extract of the BANC adult fly brain-and-nerve-cord connectome, the T1 (front-leg) VNC leg circuit, converted, imported, executed under an open-loop contract and reduced with GNATs. It follows the real-data procedure of [drosophila.md](drosophila.md), section 2.

> **Superseded import rule (18 Dec 2026).** Connectome imports keep every neuron and every synapse; dropping cells at import is not allowed. The converter now imports the complete BANC release (schema 2 of `configs/connectome/banc_v888_leg_t1.toml`): all 188,508 cells are hidden cells and every edge-list row is an edge, and the import fails unless the document holds 100.000 % of the source's neurons, connections and synapses. The T1 circuit described below is now a **view**: its motor neurons are recorded through readouts, its premotor cells are shown, and its descending and proprioceptive inputs are stimulated through one electrode input node (`stim_<id>`) each, so a stimulated cell keeps all of its own inputs. Every other cell is a `context` cell. `edges.min_count`, `motor_mode = "output"` and every `exclude` sign rule are refused. Signs (rule set `banc-nt-sign-v1`):
>
> - acetylcholine is excitatory; GABA, glutamate (GluCl), glycine and histamine (the ort/HisCl1 chloride channels) are inhibitory.
> - A verified transmitter (`neurotransmitter_verified`) is used when it names exactly one fast transmitter, or no fast one and exactly one modulatory transmitter; otherwise the prediction.
> - Dopamine, serotonin, octopamine and tyramine are recorded as **modulatory** (`signs.modulatory`): each such cell carries a `transmitter` tag and its synapses are `class = "modulatory"` edges with a count and no sign. The explorer keeps them in the topology but does not compile them into the fast weight matrices; [data-formats.md](data-formats.md) says exactly what the runtime does with them today.
> - A **predicted** monoamine counts only at `neurotransmitter_score` ≥ `signs.modulatory_min_score` (0.8), for every cell (19 Dec 2026). Over all verified BANC cells, monoamine predictions at score ≥ 0.8 are right 90-94 % of the time (octopamine 48/51, serotonin 39/42, dopamine 214/239), against 16-40 % over all scores. Below the score the cell's transmitter is unknown (`nt_source = "predicted-monoamine-below-score"`, `signs.other`, **provisional**): a monoamine prediction names no fast transmitter. The cell is kept and its `nt_predicted` and `nt_score` keep the prediction. A verified transmitter is taken whatever its score, and fast-transmitter predictions are not affected.
> - **Motor neurons** (`[signs.motor]`). The central synapses (onto other neurons) and the neuromuscular junction carry separate signs. The NMJ is glutamatergic and excitatory (`nmj = "excitatory"`), recorded on each motor neuron as `nmj_sign` and used for its readout relay. For the central synapses, a motor neuron takes its verified transmitter (30 cells, all glutamate). Failing that, a predicted monoamine with score ≥ `signs.modulatory_min_score` (0.8, the all-cell threshold above) makes it an aminergic efferent, modulatory: one octopaminergic (EFFabg19) and one serotonergic (MNx05). Every other motor neuron takes `assumed_transmitter` (glutamate) and its rule, marked **provisional** (773 cells). Its prediction is not used: 28 of the 30 verified motor neurons are mispredicted, 22 of them as GABA at scores up to 0.84. Every motor neuron is kept; each one records its `nt_predicted` and `nt_verified`.
> - A cell whose transmitter is unknown keeps `signs.other` (excitatory), marked **provisional** in the ledger and the report.
> - Glia, trachea and `not_a_neuron` segments are passive, non-spiking graded cells (`[[passive]]`: `Glia:passive`, `Trachea:passive`, `NotANeuron:passive`). Cells with no class stay neurons and are listed in the report (`cells_without_class`).
>
> On the complete release (188,508 cells, 13,620,865 connections, 42,309,621 synapses) the report's sign classes are: excitatory 90,006 cells (6,893,230 connections, 21,880,742 synapses); inhibitory 52,739 (5,329,234; 16,856,175); modulatory 1,479 (189,434; 422,031); excitatory-provisional 43,511 (1,187,419; 3,117,079); inhibitory-provisional 773 (21,548; 33,594), the motor neurons with an assumed transmitter. The modulatory cells are 623 with a verified monoamine, 854 with a prediction at score ≥ 0.8 (623 dopamine, 185 serotonin, 27 tyramine, 19 octopamine) and the 2 aminergic efferents. The all-cell score threshold moved 10,102 cells from modulatory to excitatory-provisional (predictions below 0.8: 6,774 dopamine, 1,742 octopamine, 1,528 serotonin, 58 tyramine); before it, 11,581 cells (1,173,714 connections, 2,942,129 synapses) were modulatory and 33,409 (203,139; 596,981) excitatory-provisional. The 805 motor neurons are 30 inhibitory (verified glutamate), 2 modulatory and 773 inhibitory-provisional; before the motor rule (`signs.motor_outputs = "inhibitory"`), all 805 were inhibitory. The verified-monoamine rule also moved 78 other cells to modulatory (40 dopamine, 28 tyramine, 8 octopamine, 2 serotonin; previously 37 unknown, 28 acetylcholine, 12 glutamate, 1 GABA). Passive: 12,750 glia, 162 trachea, 195 `not_a_neuron`; 28,632 cells have no class. The extract took 91 s at a 2.8 GB peak.
>
> The explorer imports the complete document (1.47 GB) as a stream: every neuron and synapse is in the topology (2.6 GB object), at a 2.96 GB peak RSS in 3 min 4 s under a 12 GiB memory cap. The source is structural-only: a dense native snapshot of 188,508 hidden cells would need 570 GB of matrices, past `DENSE_SNAPSHOT_MAX_BYTES` (1 GiB, about 8,190 hidden cells), until row-sparse runner storage lands. The counts, the 0.05 scale calibration and the GNAT results in sections 3-9 were measured on the old reduced circuit and have not been re-run on the complete network.

**Research use only.** The extract is a wiring diagram with declared, uncalibrated dynamics. Its results are statements about this simulated network under this contract; they are not claims about fly behaviour or physiology.

## 1. Dataset

| Field | Value |
|---|---|
| Dataset | BANC (Brain And Nerve Cord), CAVE materialisation 888 |
| Release | Harvard Dataverse publication version V3, doi:10.7910/DVN/7WTH1N; edge list `simple_v3` |
| Specimen | one adult female *Drosophila melanogaster*, brain and ventral nerve cord |
| Licence | CC BY 4.0 (http://creativecommons.org/licenses/by/4.0), research use |
| Location | `cpu-b:<archive>/connectomes/banc_v888/` (not in Git) |

Cite both the paper and the dataset:

- Bates AS, Phelps JS, Kim M, Yang HH, ... Wilson RI, Lee W-CA (2026). "Distributed control circuits across a brain-and-cord connectome". *Nature* 656:957-970. https://doi.org/10.1038/s41586-026-10735-w
- Bates, Alexander S.; Phelps, Jasper S.; ...; Lee, Wei-Chung Allen, 2026, "Publication version: Distributed control circuits across a brain-and-cord connectome", https://doi.org/10.7910/DVN/7WTH1N, Harvard Dataverse, V3.

The licence and both citations are also in the sparse file's `dataset.licence` field (the `dataset` block has no separate citation field).

Source files used by the converter (MD5 as published in `MD5SUMS.expected`, verified at download and again on the working copies; SHA-256 recorded in every extract):

| File | Rows | MD5 | SHA-256 |
|---|---|---|---|
| `banc_888_meta.feather` | 188 508 | `6275eda42f98c49539d1ab513d979d09` | `819bbcff476e52702d6f8d8604ce1f12d1d7b11942281df2f49df2a73a6f15a5` |
| `banc_888_edgelist_simple_v3.feather` | 13 620 865 | `08542b0771db7418ed474be60dc9886c` | `8c296e946f3c69a8c7222f30ad75fa8a98eeb189124fec6df829c9125f4be64b` |

Both are Arrow IPC (feather v2) files: the metadata in 3 record batches, the edge list in 208. All IDs and most labels are strings; `proofread` is the string `TRUE`/`FALSE`; `position` is `"x, y, z"` in voxels of 4 × 4 × 45 nm. The edge list has one row per directed pair (`pre`, `post` as `banc_888_id`) with the synapse `count` and no threshold.

## 2. Converter

`crates/aarnn-connectome-import` (binary `aarnn-connectome-import`) is a Rust tool with no dependency on the runtime:

- **Reading.** `arrow-ipc` 57 reads the feather files batch by batch (LZ4-frame and ZSTD buffer compression supported). String columns may be `Utf8`, `LargeUtf8`, `Utf8View` or an `Int32`-keyed dictionary (R factors).
- **IDs.** Every ID is parsed as an exact `u64` from its decimal string and written back as a JSON string. A non-integer or overflowing ID, a duplicate `banc_888_id` or a count outside `u32` is an error.
- **Two passes over the edge list.** The first keeps the edges at or above `edges.min_count` and drives the selection. The second accumulates, for every modelled cell, its total input synapses (any count, any presynaptic cell) and the below-threshold connections inside the selection, for the report.
- **Output.** An `aarnn-explorer-sparse-v1` document, and a report (`aarnn-connectome-import-report-v1`) with the expanded configuration, counts by group, leg, side and type, kept and dropped edges by reason, excluded neurons by reason and input coverage.
- **Contract generation.** `suite` resolves a contract spec, whose drivers are named by BANC cell type, side, group or sensory target, against the extract's input neurons and writes an explorer task suite.
- **Body mapping.** `body-map` maps the motor-neuron readouts onto a body profile's leg actuators (section 7).

```bash
cargo build --release -p aarnn-connectome-import
target/release/aarnn-connectome-import extract \
  --config configs/connectome/banc_v888_leg_t1.toml \
  --meta /path/to/banc_888_meta.feather \
  --edges /path/to/banc_888_edgelist_simple_v3.feather \
  --out banc_leg_t1.sparse.json --report banc_leg_t1.report.json
# Ensemble variants: --glutamate excitatory|inhibitory, --scale X (exclusion and --min-count were removed: the import is complete)
target/release/aarnn-connectome-import suite \
  --sparse banc_leg_t1.sparse.json \
  --contract configs/connectome/banc_leg_t1_open_loop.contract.toml \
  --out examples/explorer/tasks/banc_leg_t1_open_loop.toml
target/release/aarnn-connectome-import body-map \
  --sparse banc_leg_t1.sparse.json \
  --profile sim/content/embodiments/generated/drosophila_banc.json --out banc_leg_t1.body-map.json
```

Tests (`cargo test -p aarnn-connectome-import`) write a small BANC-shaped release as real feather files (the edge list LZ4-compressed, two batches each). They cover:

- exact IDs that are not representable as `f64`;
- every selection rule and every drop reason;
- the sign rules, the switchable glutamate rule and verified-transmitter precedence;
- thresholds, both motor modes, coverage and checksums;
- determinism and contract resolution;
- the body mapping.

With `--features explorer-check`, a further test round-trips the extract through the explorer's own `from_sparse` importer and checks the compiled weights.

### Each neuron carries

| Field | Content |
|---|---|
| `id` | exact `banc_888_id` (string) |
| `role` | `sensory` (inputs), `hidden`, `output` |
| `type` | the dynamics class, the key into `dynamics.cell_types`: `DN:<nt>`, `SN:<function>:<nt>`, `IN:<nt>`, `MN:leg`, `MN-readout` |
| `region` | `neuromere` (T1, T2, ...) or BANC `region` |
| `position`, `position_kind` | `position` × (4, 4, 45) nm, `measured` (readouts: their motor neuron's, `inferred`) |
| annotations | `group`, `super_class`, `cell_class`, `cell_type`, `manc_cell_type`, `side`, `neuromere`, `nerve`, `hemilineage`, `cns_network`, `body_part`, `peripheral_target_type`, `cell_function` |
| sign source | `nt`, `nt_source` (`verified`, `predicted`, `predicted-below-min-score`, `predicted-monoamine-below-score`, `missing`), `nt_score`, `sign`, `sign_source` |

The explorer's importer reads `id`, `role`, `type`, `region`, `position` and `position_kind`, and ignores the annotations, which stay in the file for analysis. `units` is `{"weight": "synapse-count", "delay": "ticks", "position": "nm"}`. Each edge carries `pre`, `post`, `count`, `sign` and `class: "chemical"`; the 139 readout relays carry an explicit `weight` instead (an explicit weight overrides `count-sign-scale`).

## 3. Selection

The selection is configured in `configs/connectome/banc_v888_leg_t1.toml`. The expanded configuration is copied into the report, and every parameter that changes weights is part of the assumption version (for example `banc888-leg-v1/banc-nt-sign-v1:ach-exc,gaba-inh,glu-inh,gly-inh,other-excl,nt-ver,score-0/min-5/scale-0.05/mn-readout-20`). The sparse file's `dataset.coverage` repeats the selection in one line.

The selection runs in order, on proofread neurons only (`proofread = TRUE`):

1. **Outputs: leg motor neurons.** `super_class = motor` and `body_part_effector` in the selected legs and sides.
2. **Hidden: premotor neurons.** BANC has no premotor label, so premotor is derived from connectivity. A premotor neuron is a `ventral_nerve_cord_intrinsic` neuron with at least one connection of ≥ 5 synapses onto a selected motor neuron.
3. **Inputs: descending neurons.** `super_class = descending` neurons with a connection of ≥ 5 synapses onto a premotor or motor cell.
4. **Inputs: leg proprioceptors.** `super_class` sensory or sensory_ascending, with `cell_function = proprioception`, a `body_part_sensory` on a selected leg (multi-part values such as `coxa,front_leg` count), the selected sides, and a connection of ≥ 5 synapses onto the circuit.
5. **Edges.** An edge is kept when both ends are selected, it has ≥ 5 synapses and the native format has a slot for it.

### Why T1 only

The full leg circuit (all six legs) has 5047 premotor neurons, 391 motor neurons and 988 descending inputs. The explorer's execution backend is the legacy runner, whose matrices are dense (about 8 bytes × H² each, plus a JSON copy of about 32 bytes per entry per trial). Measured on this extract, one 1 ms step of the T1 circuit (H = 1771) takes about 40 ms, so the six-leg circuit (H ≈ 5400, about 9 times the matrix size) would take about 0.4 s per step. The extract is therefore the T1 (front-leg) segment, both sides, as the brief allows. The converter selects any leg set; `legs = ["front_leg", "middle_leg", "hind_leg"]` gives the full circuit.

### Counts (T1, both sides)

| Group | Role | Count | Notes |
|---|---|---|---|
| Descending neurons | sensory (input) | 800 | 399 left, 401 right (one soma annotated A5); 16 excluded for transmitter (9 unknown, 4 serotonin, 2 octopamine, 1 dopamine) |
| Leg proprioceptors | sensory (input) | 315 | 160 chordotonal organ, 55 + 26 hair plate (incl. CoHP), 35 campaniform sensillum, 31 orphan, 8 unannotated; 158 left, 157 right |
| Premotor neurons | hidden | 1632 | 825 ACh, 438 GABA, 369 glutamate; 1511 in T1, 73 in T2, 30 in T3, 11 abdominal, 7 unannotated; 1602 in `cns_network = leg VNC` |
| Leg motor neurons | hidden | 139 | 69 left, 70 right; each drives one readout |
| Motor readouts | output | 139 | one per motor neuron |
| **Total** | | 3025 | 1115 inputs, 1771 hidden, 139 outputs |

Every contract driver is present: DNg100 (BDN2), DNp09 (P9), DNg97 (oDN1), DNa01 and DNa02 on both sides, and all four MDN. One DNa13 was excluded (no transmitter).

| Edges | Edges | Synapses |
|---|---|---|
| Kept (≥ 5 synapses, both ends selected) | 52 952 (29 165 excitatory, 23 787 inhibitory) | 975 519 |
| Readout relays (explicit weight 20) | 139 | n/a |
| Dropped: onto an input neuron (inputs are imposed) | 7 973 | 141 231 |
| Dropped: motor-neuron central outputs | 25 | 168 |
| Below 5 synapses inside the selection | 200 052 | 326 508 |
| Referencing IDs missing from the metadata | 0 | n/a |

**Input coverage.** Coverage is the fraction of each modelled cell's input synapses (all presynaptic cells, any count) that the extract keeps:

- premotor neurons: median 35 % (10th-90th percentile 12-63 %);
- motor neurons: median 77 % (47-86 %).

The rest comes from cells outside the extract (other VNC interneurons, ascending neurons, other leg segments) and from connections below 5 synapses. Premotor dynamics are therefore driven by a minority of their real input.

**Transmitter sources.** 1364 of the 1632 premotor neurons and 190 of the 315 proprioceptors take their transmitter from `neurotransmitter_verified`; the rest, and 716 of the 800 descending neurons, from the prediction.

## 4. Assumptions

Every one of these is a declared modelling choice. None is inferred from wiring alone.

1. **Inputs are imposed.** Descending neurons and proprioceptors are the sensory role. Their activity is set by the task, and synapses onto them are dropped (7973 edges). A point-neuron model cannot represent axo-axonic or presynaptic modulation of a descending or sensory terminal; driving the terminal's soma from VNC feedback would be a different, wrong model.
2. **Motor neurons are hidden cells with readouts** (`motor_mode = "hidden-with-readout"`). This keeps direct descending → motor and proprioceptor → motor synapses (the native format has no input → output slot; in the T1 selection, direct descending → motor synapses are about 9 % of descending output). Each motor neuron drives one output readout through an explicit weight of 20, a relay that fires on each motor-neuron spike. `motor_mode = "output"` drops those synapses instead and is available.
3. **Motor-neuron central outputs are not modelled.** The transmitter predictions for leg motor neurons are mostly GABA (260 of 391), whereas the 30 with a verified transmitter are glutamatergic, as fly motor neurons are at the muscle.
4. **Signs** come from the presynaptic neuron's transmitter (rule set `banc-nt-sign-v1`):
   - acetylcholine +1;
   - GABA −1;
   - glutamate −1, inhibitory through GluCl in the fly CNS. This is an assumption: some glutamatergic synapses are excitatory. It is switchable for an ensemble (`--glutamate excitatory|exclude`);
   - glycine −1;
   - dopamine, serotonin, octopamine, tyramine, histamine and unknown: the neuron is excluded.

   The transmitter is taken from `neurotransmitter_verified` when that names exactly one fast transmitter, otherwise from `neurotransmitter_predicted`. No minimum prediction score is applied (`min_nt_score = 0`).
5. **Threshold.** Connections with fewer than 5 synapses are excluded (configurable; `--min-count`).
6. **Weights** are count × sign × scale, in native AARNN current units (`count-sign-scale`). The scale (section 5) is a calibration choice, not a measured synaptic strength.
7. **Cell dynamics.** One generic regular-spiking Izhikevich cell (`izh_preset = "RS"`) for every class, with no tonic current, adaptation, dendritic nonlinearity, short-term plasticity or homeostasis. The connectome gives no intrinsic properties. Real VNC interneurons include non-spiking (graded) cells, which this model does not have.
8. **Delays.** The legacy runner's stage delays apply (hidden → hidden 1 tick, sensory → hidden and hidden → output 0). Conduction distances are not used.
9. **Network.** The explorer compiles the extract with the designed-circuit overrides: growth, plasticity, morphology, rhythms and neuromodulation off, and reliable release (`p_release_default = 1`). The cold start is silent.
10. **Positions** are BANC `position` converted to nm (voxel × 4, 4, 45). They are recorded but not used by the dynamics.

## 5. Weight scale: a calibration, not a measurement

Weights are count × sign × scale. One global scale stands in for every unknown synaptic strength, so it was chosen by a declared rule, with `crates/aarnn-connectome-import/examples/calibrate_scale.rs`.

**Probe.** For each candidate scale, the probe compiles the extract with the explorer's own importer and runs every contract task once (development seed 1) through the real runner. It records:

- hidden spikes;
- the hidden cells that spiked;
- the motor readouts with a window mean above 0.01;
- the mean and maximum readout;
- the mean pairwise cosine similarity of the tasks' motor patterns (readout-mean vectors, over the tasks with any output).

Scales 0.05-0.09 were run with 400 ms trials on gpu-b; 0.1 and 0.25 with 600 ms trials locally.

| Scale | BDN2 | P9 | oDN1 | turn L | turn R | MDN | FeCO L | rest | Pattern cosine (mean) |
|---|---|---|---|---|---|---|---|---|---|
| 0.05 | 240 / 29 | 0 / 0 | 190 / 16 | 5 / 1 | 7 / 3 | 3 / 0 | 204 / 22 | 0 / 0 | **0.46** |
| 0.06 | 306 / 40 | 0 / 0 | 295 / 29 | 298 / 41 | 304 / 35 | 7 / 0 | 312 / 33 | 0 / 0 | 0.98 |
| 0.07 | 374 / 53 | 0 / 0 | 345 / 42 | 384 / 46 | 359 / 43 | 10 / 0 | 380 / 48 | 0 / 0 | 0.96 |
| 0.08 | 436 / 61 | 0 / 0 | 443 / 58 | 446 / 59 | 420 / 56 | 436 / 59 | 446 / 57 | 0 / 0 | 0.98 |
| 0.09 | 516 / 69 | 0 / 0 | 491 / 66 | 498 / 66 | 513 / 63 | 497 / 64 | 496 / 64 | 0 / 0 | 0.99 |
| 0.1 | 576 / 70 | 0 / 0 | 566 / 73 | 564 / 70 | 578 / 70 | 559 / 64 | 576 / 69 | 0 / 0 | |
| 0.25 | 1223 / 113 | 1196 / 115 | 1199 / 115 | 1216 / 115 | 1209 / 115 | 1192 / 115 | 1208 / 114 | 0 / 0 | |

Each cell gives the hidden cells that spiked (of 1771) and the active motor readouts (of 139).

**There is a sharp transition between 0.05 and 0.06.**

- **Below it (0.05)**, activity propagates selectively. BDN2, oDN1 and the FeCO drive recruit different populations of 190-240 cells and 16-29 motor neurons. The turning drives reach 5-7 cells and 1-3 motor neurons. MDN barely propagates, and P9 not at all.
- **From 0.06**, almost any drive ignites the same network-wide mode. It spans 300-500 cells and 40-70 motor neurons, and its motor pattern is nearly identical whatever the input (cosine 0.96-0.99). It grows with the scale: at 0.25, 1200 cells and 115 of 139 motor neurons, P9 included.

The recurrent excitatory premotor network (825 cholinergic cells, 29 165 excitatory edges) has no setting of a single global gain between these two regimes. A uniform count-to-weight conversion cannot give DN-specific motor patterns that also reach most motor neurons.

**Rule.** The scale is the largest value on a 0.01 ladder at which the drives keep task-specific motor patterns: **0.05**. The runaway-regime extract at 0.08 is built as a contrast (`extract --scale 0.08`; assumption version `...scale-0.08...`).

## 6. Functional contract

The contract spec is `configs/connectome/banc_leg_t1_open_loop.contract.toml`; the generated suite is `examples/explorer/tasks/banc_leg_t1_open_loop.toml`. It has 8 tasks, each run from a cold start with frozen plasticity. Drivers are named by BANC cell type and resolved to exact IDs; the suite header lists them.

| Task | Drive | Duration |
|---|---|---|
| forward-bdn2 | BDN2 (DNg100), both sides | 400 ms |
| forward-p9 | P9 (DNp09), both sides | 400 ms |
| forward-odn1 | oDN1 (DNg97), both sides | 400 ms |
| turn-left | left DNa01 + DNa02 | 400 ms |
| turn-right | right DNa01 + DNa02 | 400 ms |
| backward-mdn | all four MDN | 400 ms |
| feco-left | the 82 left front-leg chordotonal-organ afferents (FeCO and others), 60 Hz | 400 ms |
| rest | none | 200 ms |

The other names come from the BANC codex `other_names` table (BDN2 = DNg100, oDN1 = DNg97) and from MANC/FAFB usage (P9 = DNp09).

How the tasks run:

- **Drive.** Descending drive is 100 Hz (0.2 per 2 ms frame), from 50 ms, with ±4 ms onset jitter.
- **Measure.** Every one of the 139 motor readouts, as its mean activation over 100-400 ms (100-200 ms for rest).
- **Criterion.** `within-reference`: |candidate − intact| ≤ 0.1 × |intact| + 0.02, per readout and per task, on every trial. A readout's activation is 0.5 per spike per 1 ms step, so 0.02 is about 20 Hz.
- **Splits.** Development seeds 1 and 2; locked-validation seeds 101 and 102.

The contract is motor-output equivalence of the simulated extract under these drives. It is not a claim that the extract walks or turns, nor that these neurons do in the model what they do in the fly.

## 7. Import, baseline and GNAT analysis (scale 0.05)

All explorer runs used `configs/explorer/banc_leg_t1.toml` and `NM_REALTIME_IPC=1` (section 10), on gpu-b inside Slurm allocations. The details:

- 14 CPUs: 12 worker processes with one thread each.
- Each worker ran in a systemd user scope with MemoryMax 2 GiB and no swap; the controller in a scope with MemoryMax 8 G.

| Step | Result |
|---|---|
| `import --format sparse` | 1115 sensory, 1771 hidden, 139 outputs, 53 091 chemical synapses (29 304 excitatory, 23 787 inhibitory, including the 139 readout relays); `declared-cold-start` |
| `baseline` development (seeds 1, 2) | passes its own contract, all 8 tasks; one evaluation (16 trials) 133 s |
| `baseline` locked-validation (seeds 101, 102) | passes, all 8 tasks |
| `analyse` (method `effective-delivery-v1`, τ 5 ms, threshold 0.0067, L1 norm) | 16 complete traces. Time-shift calibration `calibrated`, chance-edge fraction 0.093 |

The calibration's suggested threshold (0.61) is reported but, as in every explorer run, not applied: the configured 0.0067 is used.

GNATs per task (means over the two development trials):

| Task | GNATs | Mean depth | Max depth | Participating neurons (incl. inputs) |
|---|---|---|---|---|
| forward-bdn2 | 30 | 3.9 | 36 | 298 |
| forward-p9 | 0 | 0 | 0 | 0 |
| forward-odn1 | 14 | 4.4 | 20 | 236 |
| turn-left | 35 | 1.0 | 1 | 8 |
| turn-right | 52 | 1.0 | 1 | 12 |
| backward-mdn | 10 | 1.0 | 1 | 7 |
| feco-left | 40 | 2.5 | 19 | 320 |
| rest | 0 | 0 | 0 | 0 |

**Participation.** Over the whole contract, 277 of the 1771 hidden cells take part in a GNAT: 217 premotor neurons (83 cholinergic, 81 GABAergic, 53 glutamatergic) and 60 motor neurons. The other 1415 premotor neurons have no event in any GNAT.

**Depth.** The forward and FeCO drives give long causal threads (maximum depth 36), against a maximum of 4 in the designed fly circuit. The threads come from recurrent excitation among premotor neurons, absent from the designed circuit. The turning and MDN drives give only single-step threads, descending neuron to one premotor cell.

**Sensitivity** (forward-bdn2, first trial): over τ × {0.5, 1, 2} and threshold × {0.5, 1, 2}, GNATs range from 3 (τ 10 ms, threshold 0.00335, giant merged threads of 775 events) to 133 (τ 2.5 ms, threshold 0.0134).

## 8. GNAT reduction and locked validation (scale 0.05)

`optimise --select min-neurons` used `optimisation.method = "gnat-group-elimination"`. Its candidates were the 1632 premotor neurons, in ascending GNAT participation; the 139 motor neurons were declared protected (`protect_cell_types = ["MN:"]`), and the inputs and readouts are protected I/O. Synapse removal was off. The search finished within its budget, after 315 proposals (182 passing) in 60 rounds, about 23 minutes on 10 workers. Every premotor neuron was decided.

| | Intact | Candidate `13239690…` | Change |
|---|---|---|---|
| Premotor neurons | 1632 | **80** | **−1552 (−95.1 %)** |
| Hidden cells (premotor + motor) | 1771 | 219 | −1552 (−87.6 %) |
| Neurons with I/O | 3025 | 1473 | −51.3 % |
| Synapses (explorer count, incl. inputs and readouts) | 53 091 | **5 462** | **−47 629 (−89.7 %)** |
| Synapse count carried by those edges | 975 519 | 152 070 | −84.4 % |
| State bytes (proxy) | 85 899 760 | 5 195 760 | −94.0 % |
| Step latency p50 (gpu-b, measured) | 15.8 ms | 1.66 ms | −89.6 % |

**Validation** (`validate --split locked-validation`, seeds 101 and 102): `behavioural_preservation` **passed**. Every one of the 139 motor readouts, in all 8 tasks, stays within 10 % + 0.02 of the intact network. `biological_validity` is `not-assessed` and resilience `not-required`.

**Export.** `export` and `verify-bundle` give status `validated`. The clean-process re-import is `ok`, and the bundle reproduces its validation (`reproduces_validation: true`).

**What was removed.**

- **Silent cells:** all 1415 premotor neurons with no event in any GNAT. They never spike under the contract, so removing them is exact.
- **Active cells:** 137 of the 217 participating ones. Their contribution stays inside the tolerance. Their participation ranges up to 134 events, so participation ranks hypotheses well but does not decide them.

**What was kept.**

- 80 premotor neurons, all of them participating: 34 GABAergic, 29 cholinergic and 17 glutamatergic, 79 in T1. The leading hemilineages are 19A (16), 16B (11), 08A (8), 17A (7) and 21A (7).
- The 139 motor neurons, protected.
- 669 of the 1115 inputs still have a synapse into the kept circuit.

**Against the designed circuit.** The designed 143-cell fly circuit lost 4 hidden cells (−2.8 %) under its own contract (drosophila.md, VX-001). Under this contract the real extract loses 95 % of its premotor neurons and 90 % of its synapses.

The difference is not evidence that the fly's leg circuit is 95 % redundant. The designed circuit was built so that every cell serves a function its contract tests; the extract was selected by anatomy alone. At the calibrated scale, the contract's drives (11 descending neurons and 82 FeCO afferents, 100 Hz and 60 Hz for 350 ms) reach only 217 of the 1632 premotor neurons. The reduction measures how much of a wiring diagram a given functional contract constrains: here about 5 %. The 80-cell core is the part of the T1 premotor network that these drives need to reproduce the motor output of this model.

A broader contract would constrain more of the circuit and remove fewer cells. It could drive other descending populations, run sustained or rhythmic proprioceptive input, test sensory-motor reflexes per joint, or run closed-loop walking.

### Contrast: the shared-mode regime (scale 0.08)

The same contract and profile were run on the 0.08 extract, on gpu-a (Slurm job 4678, 8 workers, project `gpu-a:~/banc-leg-t1-s008/project`).

- **Baselines.** The intact network passes its own contract on both splits.
- **GNAT analysis.** 544 hidden cells participate: 197 cholinergic, 162 GABAergic and 89 glutamatergic premotor neurons, and 96 motor neurons. Threads reach depth 150, and the threshold calibration is `uncertain`.

| | Scale 0.05 | Scale 0.08 |
|---|---|---|
| Premotor cells participating in GNATs | 217 | 448 |
| Search | complete, 315 proposals | budget exhausted, 600 proposals |
| Premotor neurons removed | 1552 (−95.1 %) | 1260 (−77.2 %) |
| Synapses | 53 091 → 5 462 (−89.7 %) | 53 091 → 18 063 (−66.0 %) |
| Step latency p50 | 15.8 → 1.66 ms | 18.1 → 4.30 ms |
| Locked validation | **passed** | **failed** |

At 0.08 the search kept 372 premotor neurons, and this candidate fails on the locked seeds:

- forward-bdn2 fails one readout in 1 of 2 trials;
- feco-left fails one readout in both trials.

It passed on the development seeds. In the shared-mode regime the ±4 ms onset jitter changes some motor neurons' rates, and two development seeds were not enough to reject removals that break them. More of the circuit is constrained when every drive recruits the shared mode, and a reduction there needs more development seeds.

**Rerun with six development seeds** (Slurm job 4748 on gpu-a, 29 Nov 17:19-20:41 UTC; 16 workers at nice 10 in a 28 GiB scope; project `gpu-a:~/banc-leg-t1-s008-dev6/project`). Same extract (`t1.sparse.json` SHA-256 `dfaabdf5…`), contract and profile. The suite `banc-leg-t1-open-loop-v1-dev6` uses development seeds 1-6 and locked seeds 101-104; seeds 101 and 102 are the ones the first candidate failed.

| | Two development seeds (job 4678) | Six development seeds (job 4748) |
|---|---|---|
| Search | budget exhausted, 600 proposals | budget exhausted, 600 proposals |
| Premotor neurons kept | 372 | 371 |
| Premotor neurons removed | 1260 (−77.2 %) | 1261 (−77.3 %) |
| Synapses | 53 091 → 18 063 | 53 091 → 18 089 (−65.9 %) |
| Step latency p50 (gpu-a) | 18.1 → 4.30 ms | 17.9 → 4.10 ms |
| Locked seeds | 101, 102 | 101-104 |
| Locked validation | **failed** | **passed**: all 8 tasks in 4 of 4 trials, every readout within tolerance |

The new candidate is `dd0102b4…`. `export` and `verify-bundle` give status `validated` (bundle `gpu-a:~/banc-leg-t1-s008-dev6/bundle`).

The two candidates differ by 29 cells: 1246 removals are shared, 15 are only in the new one and 14 only in the first. The extra development seeds changed which few removals were accepted, not the size of the reduction. The search again stopped on its budget, so a larger budget might remove more.

## 9. Body mapping (motor neurons → actuators)

`aarnn-connectome-import body-map` maps an extract's motor readouts onto the leg actuators of the MuJoCo fly (`sim/content/embodiments/generated/drosophila_banc.json`), which has 24 actuators: `{l,r}{f,m,r}_{coxa,femur,tibia,tarsus}`. The mapping (version `banc-mn-muscle-to-dof-v1`) groups the motor neurons by leg (`body_part_effector`), side and muscle (`peripheral_target_type`, the MANC motor-neuron type as annotated in BANC). Each actuator command is gain × (mean agonist readout − mean antagonist readout).

| Body joint | Positive (agonist) muscles | Negative (antagonist) muscles |
|---|---|---|
| coxa (yaw) | tergopleural promotor, sternal anterior rotator | pleural remotor/abductor, sternal posterior rotator |
| femur (coxa-trochanter) | trochanter flexor, accessory trochanter flexor | trochanter extensor, tergotrochanter extensor, sternotrochanter extensor |
| tibia | tibia flexor, accessory tibia flexor | tibia extensor |
| tarsus | tarsus depressor, long tendon muscle (pretarsus) | tarsus levator |

Results:

- **T1 extract.** 125 of 139 motor neurons are mapped, and all 8 front-leg actuators get both an agonist and an antagonist population (lf: coxa 6/6, femur 11/8, tibia 17/2, tarsus 11/1; rf similar). The 14 unmapped are 12 femur-reductor and 2 sternal-adductor motor neurons, whose degrees of freedom (femur rotation, coxa adduction) the body does not have.
- **Six-leg extract.** Built with `legs = ["front_leg", "middle_leg", "hind_leg"]` for the mapping only (5045 premotor, 391 motor neurons; structural at this size). 352 of 391 motor neurons are mapped, and every one of the 24 actuators has both populations. 39 are unmapped: 34 femur reductor, 5 sternal adductor.
- **Side check.** For every mapped neuron the motor nerve's side matches the soma side.

Assumptions of the mapping:

- the body's femur joint stands for the coxa-trochanter joint, and its tarsus joint for the tarsus and pretarsus;
- promotor and anterior rotator are protraction;
- muscle force and activation dynamics are not modelled;
- the sign of each MuJoCo joint angle relative to the anatomical direction is not verified.

**Status.** The mapping drives the closed-loop profile `drosophila_banc_leg_t1` (section 9b). That profile is a harness profile (`aarnn-closed-loop-profile-v1`), not a compiled embodiment of `sim/content/embodiments`, and joint signs remain unverified.

## 9b. Closed loop in the body (`drosophila_banc_leg_t1`)

The question: does the open-loop reduction keep in-body function, given that 1415 of the removed cells were silent under the open-loop contract?

**Profile.** `aarnn-connectome-import profile` combines the extract, its body map and the `drosophila_banc` body into a closed-loop profile (`aarnn-closed-loop-profile-v1`). The configuration is `configs/connectome/drosophila_banc_leg_t1.closed-loop.toml`; the generated profile has SHA-256 `a6864f81…` and is not in Git.

- **Actuators.** The 8 front-leg actuators are driven by the motor neurons through the body map. Each population's command is ±0.25 / n per spike; a rate with a 20 ms decay drives the position servo around mid-range, as the legacy native decoder does. The 16 middle- and hind-leg actuators hold their reference pose.
- **Sensors.** Each front-leg proprioceptor gets a declared transducer on its own leg:
  - chordotonal neurons read femur-tibia angle, inverse angle or speed, in turn;
  - hair plates read coxa angle or inverse angle;
  - campaniform sensilla read femur servo load.
  
  That makes 95 angle, 93 inverse-angle, 53 speed and 35 load inputs, at 100 Hz full scale; 39 orphan or unannotated proprioceptors stay silent.
- **Conditions.** BDN2, oDN1, left turn (DNa01 + DNa02) and proprioception only. Each runs 1 s; the drive starts at 200 ms and the measurement covers 300-1000 ms.

**Harness.** `adapters/mujoco/examples/banc_closed_loop.rs` runs the closed loop. Each 2 ms frame it decodes the readouts, steps MuJoCo once, computes the sensors and steps the real AARNN runner (`aarnn_explorer::exec::run_with`).

- It is an example of `aarnn-mujoco` with `aarnn-explorer` as a dev-dependency, so the adapter's library still does not depend on the runtime.
- It ran on gpu-b (Slurm jobs 4714 and 4716): 4 runs at a time, each in a 2 GiB scope, 18-20 s per intact run and about 2 s per reduced run.

**Networks.**

- the intact extract;
- the GNAT candidate (1552 premotor neurons removed);
- 5 random reductions of the same size (1552 random premotor neurons removed, seeds 1-5);
- 3 shuffled connectomes. Every non-readout edge gets a random presynaptic cell of the same role, which keeps each cell's in-degree, out-degree and synapse counts; the sign follows the new presynaptic cell.
- a noise floor: the intact network with its drive starting 2 ms or 10 ms later, or with every transducer gain × 1.01.

**Scoring.** `aarnn-connectome-import score` compares each run with the intact run of the same condition:

- the readout window means, under the contract tolerance 0.1 × |intact| + 0.02;
- the posture: the mean over the 8 front-leg joints of |Δ window-mean angle|;
- the sample-by-sample joint error, normalised by the intact standard deviation;
- the joint-motion ratio: the standard deviation relative to the intact network.

| Network | Readouts in tolerance (of 139; bdn2 / odn1 / turn-left / proprioception) | Readout MAE | Posture error (rad) | Joint NRMSE | Joint-motion ratio |
|---|---|---|---|---|---|
| noise floor (delay 2 ms, delay 10 ms, gain × 1.01) | 139 in every case | 0.0010-0.0014 | 0.003-0.006 | 0.31-0.37 | 0.97-1.15 |
| **GNAT candidate** | **137 / 139 / 139 / 139** | 0.0020-0.0027 | **0.005-0.012** | 0.30-0.43 | 0.62-0.94 |
| random reduction, same size (×5) | 121-130 | 0.0045-0.0070 | 0.026-0.036 | 0.58-0.76 | 0.15-0.35 |
| shuffled connectome (×3) | 124-130 | 0.0054-0.0070 | 0.012-0.025 | 0.38-0.59 | 0.56-0.90 |

(Proprioception only has no drive onset, so the delay variants are identical to intact there.)

**Verdict.** Equivalence here means every readout within tolerance and a posture error ≤ 0.02 rad.

- **GNAT candidate:** equivalent in 3 of 4 conditions (oDN1, left turn, proprioception only), with posture errors of 0.005-0.006 rad, at the noise floor. Under BDN2, 2 of 139 readouts leave the tolerance and the posture error (0.012 rad) is two to three times the floor.
- **Random reductions of the same size:** never equivalent. The front legs barely move (motion ratio 0.15-0.35), and the posture errors are 5-10 times the floor.
- **Shuffled connectomes:** never equivalent.

**What the removed cells do in the body.**

- **Spikes.** In closed loop the proprioceptive input recruits cells that were silent in open loop. The intact network fires 5068-6319 hidden spikes per run, the candidate 2695-3567.
- **Weakly active motor neurons.** The motor neurons above 0.01 are 36-43 for the intact network and 24-34 for the candidate (13 for a random reduction). The contract's 0.02 floor (about 20 Hz) hides these weakly active ones.
- **Stricter floor.** Rescored with a floor of 0.005 (about 5 Hz), the readouts in tolerance are:
  - noise floor: 133-139;
  - GNAT candidate: 121-128;
  - random reductions: 95-109;
  - shuffled connectomes: 91-100.

**Conclusion.** The open-loop reduction keeps most of the in-body function at the contract's own tolerance, far better than chance reductions of the same size or rewired networks. It is not exact: a weak, proprioceptively recruited component of the motor output depends on cells that the open-loop contract never exercised.

**At scale 0.08** (Slurm job 4749 on gpu-b, 29 Nov; 14 networks × 4 conditions, 4 runs at a time, 2 GiB each). The same profile config, built against the 0.08 extract (profile SHA-256 `6e3c98ac…`; the same procedure rebuilds the 0.05 profile byte for byte). The networks are the two 0.08 GNAT candidates of section 8, 5 random reductions of the same size (1261 random premotor neurons removed, seeds 1-5), 3 shuffled connectomes and the noise floor (delay 1 ms and 5 ms, gain × 1.01).

| Network | Readouts in tolerance (of 139; bdn2 / odn1 / turn-left / proprioception) | Readouts at the 0.005 floor | Posture error (rad) | Joint NRMSE | Joint-motion ratio | Hidden spikes |
|---|---|---|---|---|---|---|
| intact | | | | | | 15 916-16 539 |
| noise floor (×3) | 139 in every case | 130-139 | 0.005-0.016 | 0.55-0.66 | 0.93-1.18 | 15 916-16 814 |
| **GNAT, six development seeds** (passed locked validation) | **139 / 139 / 137 / 139** | 131-133 | 0.008-0.017 | 0.61-0.66 | 0.89-1.22 | 13 941-14 616 |
| **GNAT, two development seeds** (failed locked validation) | **139 / 139 / 139 / 139** | 129-135 | 0.009-0.015 | 0.54-0.69 | 0.89-1.03 | 14 015-14 931 |
| random reduction, same size (×5) | 97-105 | 72-83 | 0.072-0.101 | 1.53-2.08 | 0.21-0.48 | 1 666-3 002 |
| shuffled connectome (×3) | 103-114 | 66-77 | 0.041-0.073 | 0.99-1.56 | 0.56-0.88 | 8 808-10 491 |

- **The noise floor is wider than at 0.05.** In the shared-mode regime a 1 ms onset shift moves the posture by up to 0.015 rad (0.003-0.006 at 0.05).
- **Both GNAT candidates stay at the noise floor,** even at the 0.005 floor: 129-135 readouts in tolerance, against 130-139 for the noise floor. At 0.05 the candidate fell below it (121-128 against 133-139).
  - The six-seed candidate is equivalent in 3 of 4 conditions. Under the left turn, 2 readouts leave the tolerance and the posture error is 0.015 rad, the top of the noise floor.
  - The two-seed candidate is equivalent in all 4.
  - With one run per condition, the difference between them is inside the noise.
- **The controls are far outside it.** Random reductions silence the network (10-18 % of the intact hidden spikes) and barely move the legs, with posture errors 5-6 times the noise floor. Shuffled connectomes keep 55-65 % of the spikes but lose 25-36 readouts.
- **The removed cells carry less in-body output at 0.08 than at 0.05.** The candidates fire 85-90 % of the intact hidden spikes in the same condition, against about 50 % at 0.05. At 0.08 every open-loop drive ignites the shared mode, so the contract exercises most of the cells that proprioceptive feedback recruits.

So a reduction that keeps this many cells (371 premotor) keeps the in-body function, and the open-loop locked validation was the stricter test of the two here: it rejected the two-seed candidate, which passed in the body.

**A contract with proprioceptive tasks (scale 0.05).** The lesson above was that the open-loop contract never exercises the cells that proprioceptive feedback recruits. Contract `banc-leg-t1-open-loop-proprio-v1` (`configs/connectome/banc_leg_t1_open_loop_proprio.contract.toml`) keeps the 8 tasks and adds 7:
- the right FeCO;
- the hair plates and the campaniform sensilla of each leg (60 Hz);
- a tonic drive of every annotated front-leg proprioceptor: chordotonal and hair plate at 50 Hz, campaniform at 20 Hz. This approximates the closed-loop transducers at a mid-range posture;
- BDN2 on top of that tonic drive.

It has 4 development and 4 locked seeds. The GNAT search, validation and export ran as Slurm job 4750 on gpu-a, and the closed loop as job 4751 on gpu-b. The closed loop used the same profile (`a6864f81…`) and extract (`87ad64d1…`), and reused the deterministic intact, noise-floor, shuffle and v1-candidate traces of jobs 4714/4716.

| | 8-task contract (v1) | 15-task contract (proprio-v1) |
|---|---|---|
| Search | complete, 315 proposals | complete, 396 proposals |
| Premotor neurons kept | 80 (−95.1 %) | **139 (−91.5 %)** |
| Synapses | 53 091 → 5 462 | 53 091 → 8 285 (−84.4 %) |
| Step latency p50 | 15.8 → 1.66 ms (gpu-b) | 16.0 → 2.10 ms (gpu-a) |
| Locked validation (open loop) | passed (seeds 101-102) | passed: all 15 tasks in 4 of 4 trials (seeds 101-104) |

| Network (closed loop) | Readouts in tolerance (bdn2 / odn1 / turn-left / proprioception) | At the 0.005 floor | Posture error (rad) | Joint-motion ratio | Hidden spikes vs intact |
|---|---|---|---|---|---|
| noise floor (×3) | 139 in every case | 133-139 | 0.003-0.006 | 0.90-1.15 | 0.99-1.02 |
| GNAT, 8-task contract | 137 / 139 / 139 / 139 | 121-128 | 0.005-0.012 | 0.62-0.94 | about 0.55 |
| **GNAT, 15-task contract** | **139 / 139 / 139 / 139** | **123-134** | 0.006-0.012 | 0.80-0.93 | **0.75-0.82** |
| random reduction, 1493 removed (×5) | 122-130 | 96-109 | 0.025-0.036 | 0.18-0.38 | 0.10-0.15 |
| shuffled connectome (×3) | 124-130 | 91-100 | 0.012-0.025 | 0.56-0.90 | 0.55-0.65 |

- **Equivalent in every condition.** The 15-task reduction keeps all 139 readouts within tolerance in all four conditions, and every posture error is at most 0.012 rad. Under BDN2 that error is still about twice the noise floor.
- **The weak component is partly recovered.** At the 0.005 floor the new reduction keeps 123-134 readouts, against 121-128 for the 8-task reduction and 133-139 for the noise floor. Under proprioception only (134) it is inside the noise floor; under the drives (123-126) it is not yet.
- **The cost is 59 more premotor cells** (139 rather than 80). The reduction is still 91.5 % smaller than the intact premotor population and 7.6 times faster per step.
- **Controls fail as before.** Random reductions of the new size and shuffled connectomes are never equivalent.

The tonic drive is a static stand-in for the closed loop's angle, speed and load signals. What it still misses is the motion-dependent part: speed cells see no movement in open loop. Replaying recorded closed-loop sensor traces as open-loop tasks is the next step.

**Limits.**

- The transducers are a declared stand-in, not fly proprioceptor encoding.
- Only the front legs are neural; the body is the functional-surrogate fly; there is no walking, only posture and joint motion.
- Each network ran once per condition: the runs are deterministic, but seeds were not varied beyond the noise-floor variants.

## 10. Execution notes (runner policy and cost)

- **Import cost.** Every trial re-imports its snapshot into a fresh `Runner`. For this extract the default import rebuilds the morphology twice, even with `use_morphology = false`, and costs about 6 minutes per trial. With `NM_REALTIME_IPC=1`, the runner's realtime policy, the import takes about 3 s.
  - The policy skips the import morphology rebuild and the periodic growth, metabolic, pruning, weight-maintenance and connection-presence passes, none of which a compiled explorer network uses.
  - All eight contract tasks give identical output and event digests with the policy and without it (scale 0.05, seed 1; Slurm job 4643).
  - The worker environment is cleared, so `crates/aarnn-explorer/src/worker.rs` now passes the variable through and records it in each job result (`meta.runner_env`).
- **Point-only reconstruction.** A network with at most 50 000 connections gets a point-only anatomy reconstruction on every import, O(n²) in connections. It is stored only for display and export and is never read by the dynamics. The intact extract (53 091 connections) skips it, but candidates with a hundred cells removed do not: one such worker hit the one-hour timeout. `NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1`, passed through in the same way, makes every candidate behave like the intact source; the timed-out job then took 134 s and passed.
- **Step cost.** One 1 ms step of the full extract takes about 30-40 ms on one core (gpu-b). One contract evaluation (16 trials) takes about 133 s, and less as cells are removed.
- **Parallelism.** Several runners in one process share the global Rayon pool, so the probe sets `RAYON_NUM_THREADS` to its thread count; the explorer uses one process per worker.
- **Memory.** Each worker peaks at about 1.2 GB (cap 2 GiB). Runs were made inside Slurm allocations on gpu-b and gpu-a, with systemd user scopes capping memory (`MemoryMax`, no swap), because this cluster's Slurm does not constrain memory. At least 16 GB was kept free on gpu-b.

## 11. Limits and open issues

- **Coverage.** Premotor neurons keep a median 35 % of their input synapses. The extract omits non-premotor VNC interneurons, other leg segments, ascending neurons as cells, and every connection below 5 synapses (200 052 edges, 326 508 synapses inside the selection).
- **Imposed inputs.** Synapses onto descending and sensory terminals (7973 edges) are not modelled.
- **Dynamics.** Every cell is a generic spiking cell, with no graded interneurons and no intrinsic properties. Weights use one global scale, and at that scale the model has only two regimes (section 5). The contract therefore tests motor-output equivalence of this model, not fly function.
- **Sign assumptions.** Glutamate is inhibitory. The ensemble over `--glutamate excitatory` and over scales other than 0.05/0.08 was not run.
- **Contract coverage.** P9 produces no activity at 0.05, and MDN and the turning drives reach few cells. Most of the circuit is silent under this contract (section 8), so what the reduction measures is contract coverage, not redundancy of the fly's circuit.
- **Execution scale.** The six-leg circuit (5436 hidden) is structural-only on the dense backend (section 3). The sparse backend being built on another branch is the route to it.
- **Body mapping.** The closed-loop profile is a harness profile, not a compiled embodiment, and joint signs are not verified (sections 9 and 9b).
- **Contrast at 0.08.** With two development seeds the candidate failed locked validation. With six it passes (seeds 101-104), and both candidates keep in-body function at the noise floor (sections 8 and 9b). Both searches stopped on their 600-proposal budget.
- **Not run.**
  - The `explorer_e2e` and other integration tests of `aarnn-explorer` (only `--lib` was run after the changes);
  - clippy (not in the pinned toolchain);
  - the six-leg execution;
  - closed-loop walking (only front-leg posture and motion were tested, section 9b);
  - a biological validation of any kind.

## 12. Reproduce

```bash
# Converter, extract, contract, body map (about 10 s, 0.3 GB)
cargo build --release -p aarnn-connectome-import
B=/path/to/banc_v888
target/release/aarnn-connectome-import extract --config configs/connectome/banc_v888_leg_t1.toml \
  --meta $B/banc_888_meta.feather --edges $B/banc_888_edgelist_simple_v3.feather \
  --out t1.sparse.json --report t1.report.json        # sha256 87ad64d1...658d at scale 0.05
target/release/aarnn-connectome-import suite --sparse t1.sparse.json \
  --contract configs/connectome/banc_leg_t1_open_loop.contract.toml \
  --out examples/explorer/tasks/banc_leg_t1_open_loop.toml
# Scale probe
cargo build --release -p aarnn-connectome-import --features explorer-check --example calibrate_scale
NM_REALTIME_IPC=1 NM_SIM_PAR_MAX_WORKERS=1 RAYON_NUM_THREADS=8 \
  target/release/examples/calibrate_scale t1.sparse.json examples/explorer/tasks/banc_leg_t1_open_loop.toml 0.05,0.06,0.07,0.08,0.09 8
# Explorer (12 CPUs; cap memory, e.g. systemd-run --user --scope -p MemoryMax=6G -p MemorySwapMax=0)
export NM_REALTIME_IPC=1 NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1
X=target/release/aarnn-explorer; P=banc-t1-project; C=configs/explorer/banc_leg_t1.toml
$X project init --project $P --name banc-leg-t1
$X import --project $P --format sparse --input t1.sparse.json --name banc-leg-t1
$X baseline --project $P --split development --label intact-development --config $C
$X baseline --project $P --split locked-validation --label intact-locked --config $C
$X analyse --project $P --run intact-development --config $C
$X optimise --project $P --config $C --select min-neurons --analysis intact-development-gnat
$X validate --project $P --candidate selected --split locked-validation --config $C
$X export --project $P --candidate selected --output bundle --config $C && $X verify-bundle --bundle bundle
```

The sparse extract, reports, explorer projects and bundles are not in Git: they are derived from the CC BY 4.0 BANC data and are regenerated by the commands above. The committed suite holds BANC neuron IDs and cell types (CC BY 4.0, Bates et al. 2026).

