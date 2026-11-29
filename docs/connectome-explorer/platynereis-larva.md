# Platynereis larva: a whole-body connectome in a simulated body

This page reports a simulated *Platynereis dumerilii* larva at 72 hours post fertilisation, driven by its whole-body synaptic connectome, and whether GNAT-guided reduction keeps its behaviour. Everything here is simulated. The model's behaviour is compared with its own full network, never claimed to match the animal.

Plan and progress log: [docs/execplans/platynereis-larva.md](../execplans/platynereis-larva.md).

## Summary

**The network.** 798 differentiated neurons (197 types) and 421 effector cells, with 14,086 of the published graph's 26,881 synapses. Developing neurons, fragments and unclassified cells are excluded.

**The body.** The network drives `platynereis_larva`, a 1000:1 dynamically similar MuJoCo larva with ciliary-band force generators, trunk and chaetal muscles, eyes, ciliary photoreceptors and collar receptors, in a sea-water column.

**Behaviour of the full model:**

- **Swimming:** helical, at 0.62 mm/s with one turn per 0.69 s.
- **Phototaxis:** toward-light index +0.51.
- **UV:** the larva swims down.
- **Startle:** ciliary arrest, a 36 % speed drop and chaetal extension.
- **Pressure:** the larva sinks, opposite to the animal's barotaxis, because the cPRCs drive arrest (MC) more than beating (Ser-h1).

**Reduction.**

- **GNAT bulk step:** ablating the 495 hidden cells that take part in no GNAT keeps all six open-loop tasks (development and locked splits) and all 12 closed-loop readouts.
- **Controls:** random removals of 495 cells (8 seeds) keep 1 of 6 tasks; degree-preserving shuffles keep 1 of 6.
- **Explorer optimiser on the rest:** it removed 10 inert cells and 1 more, leaving a validated, exported 292-cell candidate. All 293 single ablations of the remainder pass, so the circuit is still redundant.
- **Against the fly:** 506 of 798 cells (63 %) removed, against 4 of 143 in the designed fly circuit.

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

**Transmitters and signs.** Supplementary Table 1 gives a small-molecule transmitter for 18 of the 202 neuronal types (glutamatergic 4, cholinergic 10, serotonergic 2, dopaminergic 1, adrenergic 1) and a neuropeptide or dense-cored-vesicle entry for 135 more; 49 have none. (These are the table's counts; a figure of 53 known types does not follow from its transmitter column.) No type is annotated GABAergic or glycinergic, so no inhibitory neuron is known.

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

### 3.1 Scale: a dynamically similar 1000:1 model

The real larva is about 190 µm long and weighs about 2 µg. Its rotational inertia (~1e-17 kg m²) is below MuJoCo's minimum, so the body is built at 1000:1 in a dynamically similar fluid:

| Quantity | Model / real |
|---|---|
| length | ×1000 (1 model m = 1 real mm) |
| time | ×1 (the network's milliseconds are real) |
| viscosity | ×1e6 (1e-3 → 1e3 Pa s) |
| gravity | ×1e3 (9.81e3 m/s²) |
| density | ×1 (sea water 1025 kg/m³) |
| speed | ×1e3, so model m/s read as real mm/s |
| force, torque | ×1e12, ×1e15 |

With these factors the Reynolds number (about 0.1), the ratio of inertial to viscous time scales and the ratio of settling to swimming speed are the real larva's. The inertial relaxation time m/(6πμR) stays about 2 ms, so the body is overdamped at the 2 ms frame, as a low-Reynolds-number swimmer is.

### 3.2 Fluid

The body uses MuJoCo's ellipsoid fluid model (`fluidshape="ellipsoid"`) with the `implicitfast` integrator. A sphere of radius 85 µm (model 0.085 m), driven by a constant force or torque, settles at:

- 0.996 × the Stokes translational velocity F/(6πμR);
- 0.995 × the Stokes rotational velocity T/(8πμR³).

This holds at both 2 ms and 0.5 ms steps (the check script is `fluid_check.py`, kept with the scratch evidence; it uses the pinned venv). The inertia-box model was 28 % (translation) and 115 % (rotation) off, so it is not used.

MuJoCo applies no buoyancy in either fluid model. Each body's `gravcomp` is therefore set to ρ_water/ρ_body, so its net weight is the buoyant weight (ρ_body − ρ_water) V g at its centre of mass. The trunk, which holds the yolk, is denser than the episphere, so the larva is bottom-heavy and swims upward by default.

### 3.3 Body

| Part | Design (real units) | Degrees of freedom |
|---|---|---|
| episphere (free root) | ellipsoid 58 × 56 × 62 µm half-axes, 1030 kg/m³; eyes, eyespots and apical tuft drawn | 6 |
| trunk (three segments and pygidium) | ellipsoid 68 × 50 × 56 µm, 1060 kg/m³, on two hinges at the prototroch plane; passive restoring stiffness, longitudinal muscles as torque motors | `trunk_pitch` (+q lifts the trunk dorsally), `trunk_yaw` (+q swings it right) |
| six chaetal bundles | capsules 80 µm long on the parapodia of segments 1-3, left and right, folded backwards at rest; the parapodial muscles extend them, which raises drag (startle posture) | `chaeta_sg1l` … `chaeta_sg3r` |

Body dimensions follow the cell positions: cells span 189 µm along the body axis, 112 µm left-right and 134 µm dorsoventrally.

**Ciliary bands.** The bands are body-fixed force generators in the scene record (`scene.larva.cilia`, 45 sectors):

| Band | Body | Sectors | Nominal forward force (model N) | Spin force (model N) |
|---|---|---|---|---|
| prototroch | head | 12 | 1700 | 1700 |
| akrotroch | head | 4 | 60 | 12 |
| crescent cell | head | 1 | 25 | 0 |
| metatroch | trunk | 4 | 95 | 70 |
| paratroch I | trunk | 8 | 350 | 190 |
| paratroch II | trunk | 8 | 350 | 190 |
| paratroch III (telotroch) | trunk | 8 | 190 | 70 |

Each sector pushes the body forward, because the effective stroke runs posteriorly. Each also has a circumferential component, which spins the larva clockwise when seen from the front.

The prototroch thrust is tilted 15° dorsally. The swimming velocity is therefore off the spin axis, and the path is a helix. The sense of rotation and the tilt are design choices.

A sector's force is multiplied by its beat factor, `aarnn_embodiment::larva::beat_factor`, of the mean release of the ciliated cells mapped to it. The factor is piecewise linear in release:

| Ciliated-cell release | Beat factor | Meaning |
|---|---|---|
| 0 | 1.5 | full serotonergic drive |
| 0.30 (resting) | 1 | normal beating |
| 0.80 or more | 0 | arrest |

Each ciliated cell is bound to the sector of its band nearest to its measured azimuth about the body axis, so a band's cells act where they are in the animal.

**Calibration (brainless, resting beating, 3 seeds).**

| Measure | Value | Reference |
|---|---|---|
| path speed | 0.60 mm/s | engineering target |
| rotation period | 0.72 s | Jékely et al. 2008: one turn every 0.6-0.9 s |
| helix radius | 17 µm | — |
| helix pitch | 430 µm | — |
| vertical velocity | upward, about 0.56 mm/s | bottom-heavy |

### 3.4 Transducers (sensory channels)

| Channel | Kind | Model | Neurons driven |
|---|---|---|---|
| `platy_s_00..03_eye_{al,ar,pl,pr}` | `legacy-larva-eye` | pigment-cup acceptance cos² about the eye axis, cyan + 0.5 × UV | the PRCs of that adult eye (by name: `PRC_al*`, …), 5-6 each |
| `platy_s_04/05_eyespot_{l,r}` | `legacy-larva-eye` | narrower cup (cos⁴), lateral | eyespot PRCR3 (cholinergic) and PRCR1 of that side |
| `platy_s_06_cprc_uv` | `legacy-larva-uv` | non-directional UV-violet, first-order delay 5 s (the cPRCs depolarise after a hyperpolarising phase; Verasztó et al. 2018) | the 4 cPRCs |
| `platy_s_07_cprc_pressure` | `legacy-larva-pressure` | hydrostatic pressure (0.1 mbar per real mm) plus applied steps; graded ON response above the adapted level, threshold 10 mbar, saturation 110 mbar, adaptation 30 s (Bezares-Calderón et al. 2024) | the 4 cPRCs |
| `platy_s_08/09_vibration_{l,r}` | `legacy-larva-vibration` | water vibration amplitude | the collar receptors (hCR, ventralpygCR, doCRunp) of that side, 16-17 each (Bezares-Calderón et al. 2018) |

The transducer weight onto each driven neuron is 5.0 (native units). The physics of each kind lives in `crates/aarnn-embodiment/src/larva.rs`, shared by the native adapter (`adapters/mujoco/src/legacy.rs`) and the trials.

### 3.5 Environment

The environment is a sea-water column: a cuvette 40 mm high and 24 mm wide (real), with the surface at 40 mm and the larva released at 20 mm depth, anterior up, tilted by up to 30° and rolled at random per seed. The scene record holds the stimuli:

- a directional light (propagation direction, cyan and UV irradiance, optional on/off schedule);
- pressure steps (mbar), as in a pressure vessel;
- vibration pulses.

The trials set them per condition (section 5). The 72 hpf larva is lecithotrophic, so it has no energy-needs channels.

### 3.6 Engines and tests

The native MuJoCo adapter measures the four new sensor kinds. The body loads and passes the native suite's every-model, measurement and NPC tests (`adapters/mujoco/tests/native.rs`, now 30 models).

The generic AER pipeline (`run_sim.sh`) does not pool connectome effector cells onto body channels, so the connectome drives the body only through `platynereis-trials` (section 5).

## 4. Dynamics calibration

The receptor signs and the synaptic scale are unknown, so the dynamics are calibrated, not measured. `platynereis-trials --probe` runs the six contract conditions open-loop and reports, per condition:

- the active hidden cells;
- the spikes;
- the effector-group means;
- the most active types.

`--w-scale` sweeps the weight scale in memory.

| Weight scale (× synapse count) | Light: active cells | UV/pressure | Vibration | Reading |
|---|---|---|---|---|
| 1.0 | 610 of 798 | 593 | 571 | runaway: an all-excitatory network lights up whatever the stimulus |
| 0.4 | 281-336 | 379 | 370 | broad spread |
| 0.25 | 30-33 | 101 | 158 | selective circuits |
| 0.15 | 25-29 | 28 | 83 | propagation stops within two or three synapses |
| 0.1 | 19-25 | 20 | 64 | sensory and first-order cells only |

At a scale of 0.25-0.3 each stimulus recruits its own published circuit:

| Stimulus | Circuit recruited |
|---|---|
| light | PRC → IN1, INton, INR1, and eyespot PRCR3/R1 → MN1-3 and prototroch |
| UV or pressure | cPRC → INRGWa, INNOS, SN-NS19, SN-ASTC → Ser-h1, MC, cMNATO |
| vibration | hCR, ventralpygCR → INsplitCR, INCM, INrope → Loop, MNant, MNcrab, MNbiramous |

The wiring also explains a weak startle. Each parapodial muscle cell receives only about 1-5 synapses from MNcrab or MNbiramous, and a 200 ms vibration gives about 4 spikes per recruited cell.

**Chosen values (`platynereis-72hpf-dyn-v1`, `configs/connectomes/platynereis_72hpf.toml`):**

- weight scale 0.3;
- regular-spiking neurons (synaptic gain 1);
- graded ciliated cells with tonic current 4.0, which gives a resting release of 0.278;
- graded muscles with neuromuscular gain 12;
- other effectors graded at gain 1;
- transducer weight 5;
- a 500 ms vibration stimulus.

## 5. Behaviour contracts and the full-network baseline

### 5.1 Open-loop contract (explorer)

`examples/explorer/tasks/platynereis_open_loop.toml` is generated by `platynereis suite` (`platynereis-larva-open-loop-v1`). It has six conditions of 1.5 s from a cold start with frozen plasticity:

| Task | Stimulus | Window |
|---|---|---|
| swim | none (darkness, constant pressure, still water) | 200-1500 ms |
| light-left | cyan 0.8 on the left adult eyes and left eyespot | 300-1300 ms |
| light-right | the same on the right | 300-1300 ms |
| uv | UV 0.8 on the cPRCs | 300-1300 ms |
| pressure | pressure channel 0.8 on the cPRCs | 300-1300 ms |
| startle | vibration 1.0 on both collar-receptor channels, 300-800 ms | 300-1100 ms |

- **What is measured:** the window mean of each of the 371 locomotor effector cells (73 ciliated band cells and 298 muscles). Glands and pigment cells are outputs but are not measured, so the contract does not protect their drivers.
- **Criterion:** the same as the fly contract: within 10 % + 0.02 of the intact network, paired by seed.
- **Splits:** development seeds 1-4; locked-validation seeds 101-104.
- **Profile:** `configs/explorer/platynereis.toml` uses `effective-delivery-graded-v1` GNATs and no synapse removal.

**Full-network baseline.** The full network passes on both splits (24/24 trials each). Its step costs 7.4 ms (p50) on qc00, for 798 hidden and 421 output cells. Group means (development):

| Task | prototroch release | paratroch I | longitudinal dorsal / ventral | parapodial |
|---|---|---|---|---|
| swim | 0.278 (rest) | 0.278 | 0 / 0 | 0 |
| light-left | 0.380 | 0.304 | 0.099 / 0.204 | 0 |
| light-right | 0.328 | 0.290 | 0.002 / 0.083 | 0 |
| uv | 0.727 | 0.327 | 0.242 / 0.240 | 0.011 |
| pressure | 0.727 | 0.327 | 0.242 / 0.240 | 0.011 |
| startle | 0.527 | 0.349 | 0.065 / 0.052 | 0.035 |

### 5.2 Closed-loop behaviour contract

`platynereis-trials` couples the network to the body through the explorer's own execution path (`aarnn_explorer::exec::run_with`: the same encoder and two runner steps per 2 ms frame). Each frame:

1. it applies the previous frame's effector outputs to the body;
2. it advances MuJoCo by one 2 ms step;
3. it returns the body's transducer readings.

The conditions, with stimulus onset at 2-3 s:

| Condition | Length | Stimulus |
|---|---|---|
| swim | 8 s | darkness |
| light-side | 14 s | cyan from the +y side |
| light-top | 10 s | cyan from above |
| uv | 14 s | non-directional UV |
| pressure | 8 s | +100 mbar step |
| startle | 5 s | 500 ms vibration |

`platynereis behave` reduces each trial to twelve readouts (`platynereis-behaviour-v1`) and scores a candidate's seed means against the full network's. Tolerances are 10-20 % plus an absolute floor per readout (`tools/platynereis/src/behave.rs`); they are declared, not biological.

| Readout | Full network (3 seeds) | Brainless body (3 seeds) | Animal |
|---|---|---|---|
| swim: path speed | 0.621 mm/s | 0.597 | ~0.5-1 mm/s (order) |
| swim: rotation period | 0.695 s | 0.720 | 0.6-0.9 s |
| swim: helix radius | 17.5 µm | 17.2 | — |
| swim: vertical velocity | +0.583 mm/s | +0.561 | — |
| light-side: toward-light index (net displacement toward the source / path) | **+0.51** (0.51, 0.61, 0.40) | −0.03 (−0.01, 0.07, −0.14) | positive phototaxis |
| light-top: vertical change | −0.005 mm/s | +0.007 | upward |
| uv: vertical change | **−0.335 mm/s** | +0.010 | downward (UV avoidance) |
| pressure: vertical change (first second) | **−0.302 mm/s** | −0.003 | **upward** (barotaxis) |
| startle: prototroch beat factor (first second) | **0.53** | 1.00 | ciliary arrest |
| startle: speed ratio (first second / before) | **0.64** | 1.00 | stop |
| startle: chaeta extension | 0.119 rad | 0.049 | parapodial extension |

What the full model does:

- **Helical swimming** belongs to the body: it is the same with and without the network, which is silent at rest.
- **Phototaxis** is clear and comes from the wiring. Left illumination arrests left-side prototroch cells through the cholinergic eyespot PRCR3 and the MN1-3 cells (Jékely et al. 2008 mechanism), and the rotating larva turns toward the light.
- **UV avoidance** is reproduced in direction.
- **Startle** is reproduced: a partial arrest, a 36 % speed drop and a small chaeta extension.
- **Barotaxis is not reproduced.** Pressure and UV both reach the cPRCs. In this model, cPRC depolarisation drives the cholinergic MC cell (prototroch arrest) more strongly than the serotonergic Ser-h1 cells (faster beating), so the larva sinks under pressure, whereas the animal swims up. The synaptic connectome with uniform signs cannot separate the two responses. The animal's distinction may rest on transduction kinetics, on receptor signs or on non-synaptic signalling such as nitric oxide from INNOS (Jokura et al. 2023), none of which is in the model.
- **Light from above** gives no further upward swimming, because the bottom-heavy larva already swims up at its maximum.

## 6. GNAT analysis and reduction

**Analysis.** `aarnn-explorer analyse` on the development baseline (`effective-delivery-graded-v1`, τ 5 ms, calibrated threshold) finds:

| Task | GNATs in the first trial |
|---|---|
| swim | 0 |
| light | 4 |
| UV or pressure | 13 |
| startle | 1 |

303 of the 798 hidden cells have events inside GNATs; 495 have none.

**Why bulk removal.** The explorer's beam search extends every beam state by every passing single ablation, and on this network nearly every single ablation passes. One round would therefore exhaust any feasible budget. The GNAT hypothesis was tested as a whole instead: `platynereis plan gnat-bulk` ablates every hidden cell whose GNAT participation is at or below a threshold, and `aarnn-explorer experiment` scores it against the intact reference, with intact and sham controls (`sham_matches_intact = true`, `source_unchanged = true`).

| Removal set (development split) | Cells removed | Tasks passed | Criteria met |
|---|---|---|---|
| GNAT participation 0 (also ≤ 1 and ≤ 3: the same set) | **495 of 798** | **6/6** (locked validation: **6/6**) | **100 %** |
| GNAT participation ≤ 10 | 556 | 5/6 (startle fails) | 97.7 % |
| random, the same 495 cells' count, seeds 1-8 | 495 | 1/6 each, only swim (locked validation, seeds 1-4: 1/6 each) | 76.3-77.6 % (mean 76.7 %) |

**What the 495 cells are.**

| | Removed | Of |
|---|---|---|
| sensory neurons | 244 (69 %) | 354 |
| interneurons | 160 (55 %) | 291 |
| motor neurons | 91 (59 %) | 153 |
| synaptic edges | 2,583 | 5,195 |
| synapses | 5,099 (36 %) | 14,086 |

By transmitter, the removed cells are 342 peptidergic-only, 150 unknown and 3 cholinergic (MS-type cells). Of the 197 neuronal types, 85 are removed entirely, 48 in part and 64 kept whole.

- **Removed entirely:** every untransduced sensory system, namely the dorsolateral and dorsal sensory organs (SN-DLSO*, SN-DSO), most apical-organ neurosecretory SNs (SN-NS*, SN-WLD, SN-IRP2-burs), the mushroom-body sensory and interneurons (SNMB2, SNgolden, SNhook, SNlasso, SNtorii, SNtrpa, INMBtype2/5/6/7/9, INMBdesc2/3, MBmouth), the nuchal-organ SNs SNnuchBx and SNnuchNS, and the PU mechanosensors without a transducer (hPU, dsoPU, spinPU, parapodPU, pygCirrusPU). Also removed are motor neurons of the aciculae and other parapodial muscles not recruited (MNacic, MNantacic, MNpostacic, MNarm, MNchae, MNantelope, MNheadV, MNpostv) and the interneurons upstream of them.
- **Kept whole:** every transduced sensory type (PRC, eyespot PRCR1 and R3, cPRC, hCR, ventralpygCR, doCRunp); the cPRC circuit (INRGWa, INNOS, SN-NS19/20, Ser-h1); all ciliomotor neurons (MC, Loop, Ser-tr1, MN1-3, MNant, cMNATO, cMNdc, cMNPDF-vcl1); the startle circuit (INsplitCR, INCM, INrope, MNcrab, MNbiramous); and INton in the visual circuit.

### 6.1 Optimiser on the remainder, validation and export

The bulk set was made a persistent derived source, `platy-gnat`: `derive --interventions`, which ablates the 495 cells. `aarnn-explorer optimise` then ran on it under `configs/explorer/platynereis.toml`, with 36 workers and a proposal budget of 108.

1. **Inert cells.** The verified-inert rule (`lesion::inert_cells`) removed 505 cells in one step: the 495 ablated cells, plus 10 whose only routes to an effector ran through them. Their removal passed. The 10 are PRC_al7, hCR3l, INcomm-Upstairs_pygl2, VentraltrunkPUunp, INbackcross1_r and INbackcross3_r, SN-NS19_l, SN-NS20_r, and SN-DLSO1.1NP_l and _r.
2. **Screen.** All 293 remaining single ablations passed: no remaining cell is individually essential, because the circuits are bilateral and the sensory types have several cells.
3. **Beam.** One round of 107 children (each the inert set plus one more cell) all passed. The selected child adds MNspinning_sg2r, a motor neuron of the exocrine glands, which the contract does not measure.

The beam search needs about 100-300 full evaluations for each further cell, so the budget stopped it there. A smaller circuit very likely exists, but proving one needs either a much larger budget or another bulk step.

| | Full network | Selected candidate (`b2111d19…`) |
|---|---|---|
| hidden neurons | 798 | **292** (506 removed: 495 GNAT + 10 inert + 1 beam) |
| neurons with I/O | 1,229 | 723 |
| synaptic edges kept | 5,195 | 2,553 (−2,642) |
| synapses kept | 14,086 | 8,784 (−5,302, 38 %) |
| state bytes (proxy) | 15,808,896 | 3,446,304 (−78 %) |
| step latency p50 (qc00) | 7.15 ms | 2.36 ms |

**Validation.** On the locked split, against `platy-gnat`, the candidate is `behavioural_preservation: passed` and `reference_agreement` passes; resilience was not required. It was exported (`export`). `verify-bundle` re-imported it in a clean process and re-validated it: `status: validated`, `reproduces_validation: true`. The bundle is on qc00 at `/home/pbisaacs/platy-run/work/target/platynereis-explorer/bundle`. The same 506-cell set ablated in the full network (`experiment` on `platy`, against the full intact reference) passes 6/6 tasks on the development split (100 % of criteria) and 6/6 on the locked-validation split.

### 6.2 Reduced networks in the closed loop

| Network | Hidden | Closed-loop readouts passed (vs full, 3 seeds) | Differences |
|---|---|---|---|
| GNAT bulk (495 removed) | 303 | **12/12** | identical to 3-4 decimals |
| final candidate (506 removed) | 292 | **12/12** | startle slightly weaker: beat 0.58 against 0.53, chaeta extension 0.095 against 0.119 rad, after losing hCR3l |
| random 495 removed, seeds 1-8 (1 trial seed each) | 303 | 6-8/12 | all lose UV avoidance, the pressure response and the startle; phototaxis is kept in 3 of 8 and overshoots in 3 (index 0.65-0.79) |
| degree-preserving shuffles | 798 | 6-7/12 | lose phototaxis, UV avoidance and the startle |
| brainless body | — | 6/12 | the swimming readouts only |

The reduced networks run 3-4 times faster per step (2.3 ms for 292 cells).

### 6.3 Against the designed fly circuit

In the designed Drosophila circuit GNAT reduction removed 4 of 143 hidden cells (2.8 %): a designed circuit has almost no cell without a function in its contract. The connectome loses 506 of 798 differentiated neurons (63 %) and 38 % of its synapses under four behaviours, and every one of the 292 cells left is still individually dispensable. The larva's nervous system serves many functions the contract does not test: chemosensation, neurosecretion, mushroom-body processing and the developing parapodial motor system. A reduction preserves exactly what its contract tests (as in G2), so most of the connectome is outside these four behaviours.

## 7. Controls

| Control | Open-loop tasks passed (vs full) | Criteria met | Closed-loop readouts passed |
|---|---|---|---|
| GNAT set (495 cells) | 6/6 | 100 % | (section 6.2) |
| random 495 cells, 8 seeds | 1/6 each | 76.3-77.6 % | (section 6.2) |
| degree-preserving shuffle, seed 1 | 1/6 | 60.8 % | 7/12 |
| shuffle seed 2 | 1/6 | 54.2 % | 6/12 |
| shuffle seed 3 | 1/6 | 49.1 % | 6/12 |
| brainless body (no network) | — | — | 6/12 |

- **Shuffle construction.** `platynereis convert --shuffle-seed S` makes 98,000 double-edge swaps over the 5,195 synaptic edges. Each swap keeps every cell's in-degree, out-degree and out-strength. The transducer edges are unchanged, and the signs are re-derived from the presynaptic transmitter.
- **Shuffled networks** keep the swimming readouts, which belong to the body, and lose phototaxis, UV avoidance and startle. Their open-loop agreement (49-61 %) is below the random reductions' (77 %), so the wiring, not the cell count or the degree sequence, carries the behaviours.

**Sign ensemble (robustness to the unknown signs).** Three members (`--unknown-inhibitory-fraction 0.2`, seeds 1-3) make 36 of the 179 peptidergic or unknown presynaptic types inhibitory (845 inhibitory edges instead of 68). Against the v1 network they pass 3 of 6 tasks (84.8-94.1 % of criteria), so the unknown signs change the model's responses. The GNAT set found on v1 (495 cells), ablated in each member against that member's own intact network (`experiment`, development split), passes 6/6 tasks with 100 % of criteria in all three members. The responses depend on the signs; the removable set does not, because the removed cells stay outside every stimulated pathway whatever the signs.

## 8. Limitations

- **The body is designed, not measured.** Thrust, spin, the 15° helix tilt, the body densities, the chaetal geometry and the eye axes are engineering choices, calibrated only to speed and rotation-period targets. The sense of the helix is assumed.
- **The fluid is approximate.** Stokes drag comes from MuJoCo's ellipsoid model, applied per rigid body. There are no flow fields, no wall or ciliary-flow interactions and no squirmer hydrodynamics.
- **Signs are assumed.** 18 of 202 neuronal types have a small-molecule transmitter and none is annotated GABAergic or glycinergic, so the model is almost entirely excitatory; inhibition enters only through serotonin onto ciliated cells. The sign ensemble shows that the unknown signs change the responses (3 of 6 tasks against v1).
- **Dynamics are uniform.** Every neuron is the same regular-spiking cell, every synapse has the same scale, and there are no neuropeptides, volume transmission, gap junctions (none were reconstructed) or plasticity. The dynamics were calibrated for selective propagation, not fitted to recordings.
- **The connectome is partial.** Developing neurons, fragments, class `other` and untyped effectors are excluded: 52 % of the graph's synapses remain. The include-developing variant (`--include-developing`: 1,633 hidden cells, 21,406 synapses) measures the effect: against v1 its light responses are identical, UV and pressure differ slightly (94.9 % of criteria) and the startle most (78.7 %; ventral longitudinal muscles 0.08 off), 3 of 6 tasks. The developing ventral-cord neurons carry part of the startle output.
- **Delays are not the data's.** The legacy runner's stage delays replace any synaptic delay, and the explorer's dense path executes 798 hidden cells at about 7 ms per step.
- **Barotaxis has the wrong sign.** The pressure response sinks the larva; the animal swims up.
- **The startle is weak.** Few synapses reach each parapodial muscle, so the chaetae extend only slightly.
- **Contracts test four behaviours.** A reduction preserves exactly what its contract tests. The removed 62 % includes systems (chemosensation, neurosecretion, the mushroom bodies) that no task exercises.
- **The bulk step is not the beam search.** It is the GNAT hypothesis tested as a whole by the explorer's `experiment`. The beam optimiser runs only on the remainder.
- **The closed-loop binding is outside the generic path.** Effector cells drive the body only through `platynereis-trials`; the generic AER/`run_sim.sh` path does not pool them.
- **Nothing here is a biological claim.** Verification is not validation: the explorer's `biological_validity` remains `not-assessed`.

## 9. Reproduction

| Step | Command |
|---|---|
| data | `SOURCE.md` on qc01 (Zenodo zip, MD5 checked; `fetch_roots.sh`; `catmaid/soma_fetch.py`) |
| build | `cargo build --release -p aarnn-explorer -p aarnn-platynereis`; trials: `AARNN_MUJOCO_DIR=… cargo build --release -p aarnn-platynereis --features sim` |
| body | `target/robot-mujoco-venv/bin/python scripts/embodiment.py --profiles platynereis_larva` |
| study | `DATA=… scripts/qa/platynereis_study.sh convert`, then `import`, `baseline`, `analyse`, `bulk`, `random` (`K=495`), `shuffle`, `ensemble`, `optimise`, `final` |
| closed loop | `scripts/qa/platynereis_trials.sh LABEL SOURCE SEEDS [REMOVE_LIST]`, then `platynereis behave --reference full-s*.json --candidate …` |
| scores | `platynereis compare --suite examples/explorer/tasks/platynereis_open_loop.toml --reference <full-dev record> --candidate <result>` |

Heavy stages ran on qc00 (46 cores, 62 GB) in Slurm allocations with `--mem` caps; closed-loop batches on qc04 (8 GB cap). The run directories are `qc00:/home/pbisaacs/platy-run/work` and `qc04:/home/pbisaacs/platy-run/work`.
