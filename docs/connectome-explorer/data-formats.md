# Data formats

All records are JSON, published as immutable content-addressed objects (`objects/sha256/ab/<rest>`). A named record binds once; a name bound to a different hash is a conflict. Every record carries a schema or `schema_version`.

Objects are written and read streamed: a writer hashes the bytes as it writes them to `tmp/`, fsyncs, renames the file into place by its hash and reads it back to verify. An object up to 1 GiB (`MAX_OBJECT_BYTES`) is read whole; a larger one, up to 64 GiB (`MAX_STREAMED_OBJECT_BYTES`), is parsed from a stream hashed as it is read and refused unless the hash matches. Every object stays one file, so workers still read a snapshot by its path. A complete connectome needs this: the complete BANC v888 sparse document is 1.47 GB and its topology object 2.6 GB.

## Identity

- **Stable IDs.** Neuron IDs are the source's names: `connectome_labels.{sensory,hidden,output}_nodes`, or the `id` of the sparse interchange. They are always carried as strings, so integer dataset IDs such as FlyWire root IDs (around 7.2e17) never pass through a float. The sparse importer rejects float IDs.
- **Dense index.** A neuron's dense index (`role`, `dense`) is generation-bound and is never used as identity across a lowering. Lowering publishes an explicit `Mapping`.
- **Synapse IDs.** `pre->post`, with `:gap` appended for electrical synapses of a compiled (native) source and `:mod` for modulatory synapses.
- **Trace neurons.** Trace events carry the global index into the source topology's neuron list, in the order sensory, hidden, output, for topology generation 1.

## Native AARNN snapshot (`--format aarnn-snapshot`)

This is the runtime's own format (`aarnn_rust::runner::Snapshot`). The explorer reads:

- **Matrices**, all row-major `{rows, cols, data}`:
  - `w_in` (hidden × sensory);
  - `w_hh_rec[0]` (post × pre);
  - `w_out` (output × hidden);
  - `w_gap[0]` (symmetric);
  - `p_*`, the u32 presence patterns.
- **Topology:** `topo.layers[0][i].{type_name, region_name, x, y, z}`.
- **Coordinate frame** (`topo.coordinate_frame`, optional; `aarnn_rust::topology::CoordinateFrame`). The physical scale of the positions, recorded by the importer that placed the cells and stored, never recomputed: for a stored position `p`, the physical position in the source's space is `origin_um + um_per_unit * p` micrometres, and a length scales by `um_per_unit`. Fields: `units` (`normalised`, `um` or `nm`), `um_per_unit`, `origin_um`, `extent_um` (bounding box of the placed cells), `source_space`, `method`, `measured_cells`, `imputed_cells`, `imputation` (how cells without a measured position were placed) and `out_of_bounds_cells` (absent when 0). `aarnn-connectome-import bio` writes it (normalised positions; the report carries a copy). A position outside the plausible envelope (per axis, the 0.1-99.9 % range of the measured positions widened by 50 % of that range on each side) counts as missing: in BANC v888 three sensory cells sit at y 3.7-3.8 mm and z 11.8-12.5 mm, and alone they stretched the frame from 567 to 6,592 µm per unit. The bio import imputes such cells and counts them in `imputed_cells` and `out_of_bounds_cells`; the extract writes them with `position_kind = "out_of_bounds"`, no `position`, and the source value as `position_out_of_bounds_nm`. The rule flags no male CNS v1.0 soma. A network without a frame (designed circuits, legacy files) is in normalised scene units of no stated size, and its spatial parameters keep their meaning. With a frame the runner does two things more:
  - **Physical units** (`net.physical_units`, optional; `aarnn_rust::config::PhysicalUnits`): `volume_transmission_radius_um`, `gap_junction_radius_um`, `spawn_radius_um`, `min_node_sep_um`, `axon_contact_dist_um`, `aarnn_velocity_m_per_s`, `axon_velocity_m_per_s` and `dend_velocity_m_per_s`. When the runner loads the network or takes a configuration, each value set replaces its normalised field: a length becomes `um / um_per_unit` units and a velocity `m_per_s * 1000 / um_per_unit` units per ms (1 m/s = 1 µm/µs). A value left out keeps its normalised field. Without a frame they are ignored. No importer sets them yet.
  - **Volume-transmission sources**: the hidden cells `classify_modulatory_cell` recognises from type and region (`IN:dopamine`, `DN:octopamine`, `Neuromodulatory:serotonin`, ...). Without a frame the sources keep the legacy rule (a type name containing `neuromod` or `vip`), so the designed NAO network keeps its 25 `Neuromodulatory` cells as sources.

  Designed and legacy networks are bit-identical with this code: `src/runner/frame_tests.rs` pins the growth-heavy test network (0x4097b4b59b6b4bff after 400 steps, the origin/main 3e63242b value) and the designed NAO body network (0xf575558f7caa382c after 100 serial steps with `rng_seed` 7; the file names no seed, and the parallel decision follows live host load, so the test fixes both).

  **Provisional physical values.** These ranges are for choosing `physical_units`; none is a direct insect measurement. Citations from PubMed:
  - *Volume-transmission radius, 5-20 µm per release site.* Mammalian striatal dopamine acts within a few µm of a release site (Cragg & Rice 2004, https://doi.org/10.1016/j.tins.2004.03.011). In the fly mushroom body, dopamine acts compartment by compartment (Cohn, Morantte & Ruta 2015, https://doi.org/10.1016/j.cell.2015.11.019) and serotonin signals differ between compartments (Zeng et al. 2023, https://doi.org/10.1016/j.neuron.2022.12.034). Dopamine and octopamine release have been imaged with GRAB sensors (Sun et al. 2018, https://doi.org/10.1016/j.cell.2018.06.042; Lv et al. 2024, https://doi.org/10.1093/nsr/nwae112), but no diffusion distance has been measured in the insect. Release sites are in the neuropil, while the stored positions are somata in the cortical rind, so a soma-centred radius misplaces the field.
  - *Conduction velocity, about 0.1-3 m/s.* The fly giant fibre (about 7 µm across) conducts 20-60 times slower than vertebrate Aβ fibres (Kadas, Duch & Consoulas 2019, https://doi.org/10.1523/ENEURO.0181-19.2019). That puts it near 1-3 m/s, and thinner central axons probably at 0.1-1 m/s. Both figures are inferences.
- **Network settings and types:** `net` (authoritative network settings) and `net.neuron_types[].bio_params`.

Only single-hidden-layer snapshots are lowered. A snapshot with `runtime_state` imports as `declared-cold-start`, and lowering drops `runtime_state`.

## Sparse interchange `aarnn-explorer-sparse-v1` (`--format sparse`)

```json
{
  "schema": "aarnn-explorer-sparse-v1",
  "dataset": {"name": "...", "version": "...", "specimen": "...", "coverage": "...", "licence": "...",
              "source_files": [{"path": "...", "sha256": "..."}]},
  "units": {"weight": "aarnn-native | synapse-count", "delay": "ticks", "position": "nm | um"},
  "neurons": [{"id": "720575940612345678", "role": "sensory|hidden|output", "type": "Exc",
               "region": "...", "position": [x, y, z], "position_kind": "measured|inferred|procedural|out_of_bounds|unknown",
               "transmitter": "acetylcholine"}],
  "edges": [{"pre": "id", "post": "id", "weight": 1.0, "count": 12, "sign": 1, "class": "chemical|electrical|modulatory", "delay_ticks": 1}],
  "dynamics": {
    "cell_types": {"Exc": {"izh_preset": "RS", "graded_enabled": false}},
    "weight_conversion": "explicit-weight | count-sign-scale", "scale": 0.1,
    "assumption_version": "my-assumptions-v1",
    "net_overrides": {"aarnn_neuromod_env_enabled": false}
  }
}
```

- **Unknown fields.** Unknown top-level and manifest fields are rejected. Neuron and edge objects are read loosely: fields the explorer does not use (a converter's annotations) are ignored.
- **Streaming and budgets.** `explorer import --format sparse` never holds the document as one JSON value. It reads the file once as a stream: each neuron and edge is parsed, checked and reduced as it is read, and the reader stops with `budget-exhausted` at the first neuron past `IMPORT_MAX_NEURONS` (1,000,000) or edge past `IMPORT_MAX_EDGES` (200,000,000), before anything is stored. The fields may come in any order; edges read before their neurons are resolved at the end. The bytes read are hashed on the way, and the raw object is stored by a streamed copy that must have the same hash. There is no dense all-pairs matrix until a network is compiled for execution. Compilation writes the dense matrices straight from sorted rows to the store, so the import's peak does not grow with them; it is declined (the source is structural-only, with the reason in `limitations`) past `DENSE_SNAPSHOT_MAX_BYTES` = 1 GiB of `8 x (H x S + 2 x H x H + O x H)` bytes, about 8,190 hidden cells. That limit is set by reading the snapshot back: analysis, lesion and optimisation load it as one JSON value, measured at 6.5 x the dense size (6.7 GB at 8,000 hidden cells), and the written snapshot (0.63 x) stays within the store's whole-object read. Measured on the complete BANC release (1.47 GB document, 188,508 neurons, 13,620,865 edges): the import holds every neuron and synapse, structural-only, at a 2.96 GB peak RSS in 3 min 4 s.
- **Position unit** (`units.position`, optional). `nm` or `um`: the topology then has a coordinate frame (`um_per_unit` 0.001 or 1, origin 0; positions are kept as supplied) and the compiled snapshot carries it as `topo.coordinate_frame`. Absent: positions have no stated scale and there is no frame. `aarnn-connectome-import extract` writes `nm`.
- **Transmitter tag** (`neurons[].transmitter`, optional). The cell's transmitter (for example `dopamine`), kept in the topology (`Neuron.transmitter`).
- **Modulatory edges** (`class = "modulatory"`). A synapse of a modulatory transmitter (the fly monoamines dopamine, serotonin, octopamine and tyramine act through metabotropic receptors and partly by volume transmission; they are not fast synapses). It has a `count` (and the `transmitter`) but no `sign`; under `count-sign-scale` its weight is the unsigned strength `count x scale`. What the explorer and runtime do with it today:
  - the explorer keeps it in the topology as class `modulatory` (synapse ID `pre->post:mod`, counted in the summary's `modulatory`), so the import holds every synapse;
  - it is not compiled into the native snapshot: no `w_in`, `w_hh_rec`, `w_out` or `w_gap` entry, so it drives no fast current, and it is not a GNAT edge (GNAT reads chemical synapses) and cannot be lesioned as a synapse (no native slot);
  - the native runner has no per-synapse modulator release. It has global dopamine, serotonin, noradrenaline and acetylcholine pools, and `classify_modulatory_cell` puts a cell into a pool by its type name (`dopamin`, `serotonin`, `octopamin` and `tyramin` match; octopamine and tyramine go to the noradrenaline pool). A compiled import keeps the transmitter in the type name (`IN:dopamine`), but compilation turns `aarnn_neuromod_env_enabled` off, so these cells' spikes do not move the pools unless `net_overrides` turns it on; even then only their firing matters, not their synapses' targets;
  - a limitation records how many modulatory synapses the source has and that they are not compiled.
- **Passive cells.** A cell type may declare a graded, non-spiking membrane (`graded_enabled = true` with `graded_*` parameters in `dynamics.cell_types`); `aarnn-connectome-import` uses this for non-neurons (glia, trachea, `not_a_neuron`), which AARNN does not model as spiking neurons. Such a cell never spikes; it keeps every synapse of the source, and when it is depolarised its synapses carry graded release under its transmitter's sign (provisional when the transmitter is unknown). AARNN has no glia model (astrocyte Ca2+, gliotransmission, K+ buffering), so this is a placeholder; the converter records it, with its reason, on each cell (`passive`), in the ledger and in the report.
- **Unknown values.** Unknown weights or signs are kept as unknown (NaN): the source is structural-only, and those edges create no GNAT edges.
- **Executable sources.** With `dynamics`, and no unknown weights, the document is compiled to a native snapshot and is executable (`declared-cold-start`). Compilation applies:
  - the designed-circuit network overrides of `scripts/aarnn_circuit.py::_net`;
  - reliable release (`p_release_default` = 1.0);
  - neuromodulator transmission and environmental drive off, unless `net_overrides` says otherwise.
  
  Every one of these is recorded in the source's `assumptions`.
- **Delays.** Compiled networks use the legacy runner's stage delays (hidden→hidden 1 tick). The declared per-edge delays are therefore replaced, which is recorded in `limitations`.

## Trace (schema 1)

- **Segments.** Each segment is an object of fixed 24-byte little-endian records: `id u64 | tick u64 | neuron u32 | micro u16 | kind u16`, where kind 0 is a spike and 1 a graded equivalent.
- **Manifest.** The manifest records:
  - source and topology hashes, generation, task and seed;
  - policy, `dt_ms`, ticks, mode and time semantics;
  - coverage per population (sensory, hidden-spiking, hidden-graded, outputs, newborn);
  - segments with their hash, first/last sequence number and count, plus gaps and exclusions;
  - completeness, the output-series hash, and the output and event digests;
  - the trial's measures.
- **Load-time checks.** Loading verifies every segment hash, the segment's manifest entry and global sequence continuity.

## Job and result (`aarnn-explorer-job-v1`)

- **Job.** A job names the immutable snapshot object (path + sha256), the suite, the plasticity policy, interventions, the lowering set, I/O protection and the job kind: `evaluate`, `capture`, or `fault` (tests only).
- **Result.** The result holds the process status, any error, `source_unchanged`, the output and the wall time.

## Derived source (`aarnn-explorer-source-v1`, `format = "derived"`)

A source record whose snapshot was produced by `derive`. `derived_from` holds:
- the parent source name, record and snapshot hash;
- the preset;
- the applied interventions (with resolved synapse IDs);
- for `--lower-like`, the candidate, its hash, its source, the removed neurons and synapses, and the mapping.

`parent_capability` keeps the parent's capability.

## Candidate (`aarnn-explorer-candidate-v1`)

- **Provenance:** the source snapshot, the suite and config hashes, the profile and the selection rule.
- **Reduction:** the removed neurons and synapses, the lowered snapshot object and the mapping.
- **Evidence:** the development verdict and cost, the intact cost, the development resilience, the classification (`physical-reduction`) and `validated: false`.
- **Validation** is a separate record (`aarnn-explorer-validation-v1`).

## Mapping (lowering)

- `hidden`: source hidden ID → candidate dense index.
- `retired_neurons` and `retired_synapses`.
- `io_identity`: true.
- `filtered_config_arrays`: per-cell `[[...]]` settings filtered with the layer, such as plastic-cell or growth-parent masks.
- `notes`.

## Export bundle (`aarnn-explorer-bundle-v1`)

```text
candidate.network.json   native snapshot; loads with Runner::import_network_json
mapping.json             biological-to-candidate IDs, retired IDs
contract.json            expanded profile + task suite
validation.json          locked validation record (null when exploratory)
cost.json                intact vs candidate; measured vs estimated vs unavailable
manifest.json            status, classification, capabilities, hashes, licences, reproduction
sha256sums.txt           checksums of every file
```

`status` is one of `validated`, `validation-failed` or `exploratory-unvalidated`.

## Compatibility

All schemas are version 1. Readers reject other versions with `unsupported-capability`. Additive fields use serde defaults; removing a field needs a version bump.
