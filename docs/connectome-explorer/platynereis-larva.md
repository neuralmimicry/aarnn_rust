# Platynereis larva: a whole-body connectome in a simulated body

This page reports a simulated *Platynereis dumerilii* larva at 72 hours post fertilisation, driven by its whole-body synaptic connectome, and whether GNAT-guided reduction keeps its behaviour. Everything here is simulated. The model's behaviour is compared with its own full network, never claimed to match the animal.

Plan and progress log: [docs/execplans/platynereis-larva.md](../execplans/platynereis-larva.md).

## 1. Data

**Source.** Verasztó C, Jasek S, Gühmann M, Bezares-Calderón LA, Williams EA, Shahidi R, Jékely G (2025). *Whole-body connectome of a segmented annelid larva*. eLife 13:RP97964, doi:10.7554/eLife.97964.

- **Data and code:** Zenodo record 15830426, doi:10.5281/zenodo.15830426 (concept 10.5281/zenodo.10825370), the GitHub compendium JekelyLab/Platynereis_3D_connectome_2024 v2.0, commit `671ab7f`.
- **Positions:** the anonymous CATMAID API at https://catmaid.jekelylab.ex.ac.uk, project 11 ("HT-9-4 version 2022 for publication", the project the published graph was built from; project 30 is the April 2024 version of the same volume).
- **Licence:** CC BY 4.0, per the Zenodo record, the article, the README and CITATION.cff. The repository's LICENSE file holds the GNU GPL v3.0 text and conflicts with its own README; the Zenodo/article terms are used. Redistributing derived data needs attribution.

**Copy on qc01.** `qc01:/home/srv-archive/connectomes/platynereis_72hpf/` holds the zip, the extracted compendium (2.7 GB), the CATMAID fetches, `MD5SUMS`, `SHA256SUMS` and `SOURCE.md`. Nothing from the dataset is committed here.

| File | MD5 |
|---|---|
| `raw/Platynereis_3D_connectome_2024-v.2.0.zip` (1,872,045,815 B) | `d3b0709f94570b5eb6bb71e7263dfab3` (equals the Zenodo record) |
| `data/full_connectome_graph.gexf` | `ec30bba86a867d8a294ae4acac647a04` |
| `supplements/connectome_graph.txt` | `3d26188f6b183ba79e28bdae078e3cc3` |
| `supplements/Supplementary_Table1.csv` | `878eacda06603ff1bed6ab0e695a6c39` |
| `data/with_soma_all_annot.txt` | `29e058a5e8faec7150c5d849cb4b6d55` |
| `catmaid/roots_project11.jsonl` (2,675 roots) | `5c2b9a5022ecc79b46aa23b764e7bcc2` |
| `catmaid/soma_project11.jsonl` (2,675 soma tags) | `8f1ab40675724760dd4a07055fd06054` |

The converter pins the SHA-256 of each file it reads (`configs/connectomes/platynereis_72hpf.toml`) and refuses any other.

**What the published graph is.** `code/connectome_from_CATMAID.R` fetches all 32,381 synapses of project 11, merges them into a weighted directed graph, removes nodes with fewer than four connections and keeps the largest component: 2,675 nodes, 14,066 edges and 26,881 synapses (weights are synapse counts). Synapses are monoadic; there are no gap junctions.

**Positions.** Each node's position is its CATMAID node tagged `soma` (2,202 nodes); fragments have no soma. The root equals the soma for 2,144 of them; the other 58 roots lie elsewhere, so roots are used only as a fallback. Positions are project coordinates in nm, converted to µm.

**Two defects of the published files, handled by the converter.**

- `supplements/connectome_graph.txt` stores neuron names as an R named vector whose positional order differs from the node order: only 307 of 2,675 positions agree. The backtick key of each element is its skeleton ID, so names are read by key. With keys, names and cell types agree (all 23 prototroch cells are `prototroch_*`, all 22 PRCs are `PRC_*`).
- The script's duplicate-name fix (`INipsidesc_sg1l` → `INipsidesc_sg1l1`, skid 34371) drops that element's key. The single unkeyed name is assigned to the single unkeyed skid.

## 2. Conversion to `aarnn-explorer-sparse-v1`

```bash
cargo build --release -p aarnn-platynereis
target/release/platynereis convert --config configs/connectomes/platynereis_72hpf.toml \
  --data DATA --roots DATA/roots_project11.jsonl --soma DATA/soma_project11.jsonl \
  --out platy.sparse.json --report platy.report.json
target/release/platynereis suite --sparse platy.sparse.json --out examples/explorer/tasks/platynereis_open_loop.toml
```

`DATA` holds the five compendium/CATMAID files named in the config (copied from qc01).

**Identity.** Neuron IDs are CATMAID skeleton IDs, carried as strings. The transducer channels are the body's sensor names.

**Roles.**

- **Hidden:** every included neuron, sensory neurons included. In the explorer's native layout a sensory node is an input channel and cannot receive synapses, and there is no sensory→output slot. Keeping sensory neurons hidden keeps the 1,000+ synapses onto them and the sensory-neuron→effector synapses, such as the cholinergic eyespot photoreceptors onto prototroch cells (Jékely et al. 2008).
- **Output:** every included effector cell (ciliated, muscle, gland, pigment and other), as the brief allows.
- **Sensory:** ten body transducer channels, each projecting onto the sensory neurons it stimulates, as the C. elegans import does.

**What is excluded (D-001).**

| Category | Cells | Synapses to or from kept cells |
|---|---|---|
| developing neurons (neuronal skeletons without one of the 202 neuronal cell types; the paper: "no or only very few synapses") | 835 | 5,398 |
| fragments (no soma) | 467 | 2,467 |
| class `other` (no class annotation; 151 cells after reclassifying 6 typed neurons, below) | 151 | 559 |
| untyped effectors | 3 | 33 |

Six typed neurons carry class `other` in the graph (MNring ×2, MBmouth ×2, MNchae, INcomm-Upstairs); their Supplementary Table 1 class is used. The cell-type annotation of every typed node agrees with its per-cell CATMAID annotation (1,234 checked, 0 mismatches).

**What is kept.**

| | Count |
|---|---|
| hidden neurons | 798 (354 sensory, 291 inter-, 153 motor neurons) of 197 neuronal types |
| output effector cells | 421 of 53 types (189 parapodial muscles, 83 longitudinal muscles, 26 other muscles, 73 ciliated band cells, 23 pigment, 11 gland, 16 other) |
| sensory channels | 10 |
| synaptic edges | 5,195 (14,086 synapses; 52 % of the graph's) |
| dropped edges | 8,853 with an excluded endpoint (12,766 synapses); 18 from an effector (29 synapses: no native slot) |

The 966 differentiated neurons of the paper are all 966 cells annotated `celltype` in the volume; 798 of them (plus the 6 reclassified) are nodes of the synaptic graph.

**Transmitters and signs.** Supplementary Table 1 gives a small-molecule transmitter for 18 of the 202 neuronal types (glutamatergic 4, cholinergic 10, serotonergic 2, dopaminergic 1, adrenergic 1) and a neuropeptide or dense-cored-vesicle entry for 135 more; 49 have none. (The brief's "53 of 202" counts a different notion of known transmitter; the table's exact counts are these.) No type is annotated GABAergic or glycinergic, so no inhibitory neuron is known.

- Every edge carries `sign_basis`: `transmitter X (receptor sign assumed)`, `assumed (peptidergic: no fast transmitter known)`, `assumed (unknown: ...)` or a target rule.
- Assumption `platynereis-72hpf-dyn-v1`: every transmitter class is excitatory onto neurons and muscles; serotonergic synapses onto ciliated cells are inhibitory, because serotonin raises ciliary beat frequency and suppresses closures, while a ciliated cell's depolarisation is a closure (D-003). This gives 68 inhibitory edges (461 synapses) of 5,195.
- The sign ensemble (`--unknown-inhibitory-fraction F --ensemble-seed S`) makes a seeded fraction of the peptidergic and unknown presynaptic types inhibitory.

**Dynamics.** Weight = synapse count × sign × scale (`count-sign-scale`). Neurons are regular-spiking Izhikevich cells. Effectors are graded: ciliated band cells hold a tonic resting release (normal beating), cholinergic input raises it (closure) and serotonergic input lowers it (faster beating); muscles rest at zero. The calibrated values are in section 4.

**Body frame.** Built from annotations: x anterior (episphere centroid minus pygidium centroid), y left (left-side minus right-side centroid, orthogonalised), z = x × y. The dorsal longitudinal muscles' centroid lies 55.7 µm above the ventral ones', so z is dorsal. Cells span 189 µm along x, 112 µm along y and 134 µm along z. Every neuron carries its body-frame position (`body_um`).

## 3. Body and environment: `platynereis_larva`

Generated by `scripts/embodiment.py` with `scripts/embodiment_platynereis.py` into `sim/content/embodiments/generated/platynereis_larva.{xml,json,config.json}`; the pinned MuJoCo 3.17 Python environment compiles it.

```bash
target/robot-mujoco-venv/bin/python scripts/embodiment.py --profiles platynereis_larva
```

(results to be added)
