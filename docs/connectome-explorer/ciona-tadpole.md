# Ciona tadpole larva: a real connectome in a simulated body, and its GNAT reduction

This study drives a simulated *Ciona intestinalis* tadpole larva with the larva's published connectome and asks whether the explorer's GNAT-guided reduction keeps its behaviour. Everything here is simulated. The connectome is real; the cell dynamics, the transducers and the body are declared engineering assumptions, so a preserved behaviour is a property of this model, not of the animal. The living plan is [docs/execplans/ciona-tadpole.md](../execplans/ciona-tadpole.md).

RESULTS_PLACEHOLDER

## 1. Data and provenance

- **Connectome.** Ryan K, Lu Z, Meinertzhagen IA (2016). The CNS connectome of a tadpole larva of *Ciona intestinalis* (L.) highlights sidedness in the brain of a chordate sibling. eLife 5:e16962, DOI 10.7554/eLife.16962. Licence CC BY 4.0 (copyright Ryan et al.).
- **Transmitters.** Kourakis MJ et al. (2019). Parallel visual circuitry in a basal chordate. eLife 8:e44753, DOI 10.7554/eLife.44753. Licence CC BY 4.0.
- **Not used.** The PNS paper (Ryan, Lu and Meinertzhagen 2018, J Comp Neurol, DOI 10.1002/cne.24353) is closed. PNS cells enter only as they appear in the 2016 matrices and its Figure 1 cell-type key.
- **Archive.** `qc01:/home/srv-archive/connectomes/ciona_ryan2016/` holds the seven eLife source-data workbooks (3.37 MB, `raw/`), the five Kourakis 2019 source files (`kourakis2019/`), both article records, `SOURCE.md` (citations, licences, URLs), `MD5SUMS`, `SHA256SUMS` and `download.log`. Nothing from the datasets is committed.

| File | URL | MD5 |
|---|---|---|
| `elife-16962-fig1-data1-v1.xlsx` (cell-type key) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig1-data1-v1.xlsx | `ebce1650b203b3a6d386b9fe8755ec2a` |
| `elife-16962-fig2-data1-v1.xlsx` (vesicle types) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig2-data1-v1.xlsx | `599245b37cad521a8e735f192e90ab09` |
| `elife-16962-fig3-data1-v1.xlsx` (neuron summary, soma positions) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig3-data1-v1.xlsx | `56256cf5b985383af68575f814616838` |
| `elife-16962-fig4-data1-v1.xlsx` (synapse totals) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig4-data1-v1.xlsx | `3db413635fdfe44e671d321f465ccf04` |
| `elife-16962-fig10-data1-v1.xlsx` (relay inputs to the MG) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig10-data1-v1.xlsx | `2862d28eb30ff95bf7774f28f5b7d3ed` |
| `elife-16962-fig16-data1-v1.xlsx` (chemical matrix) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig16-data1-v1.xlsx | `1589339de2c6735c22fa6a6555801069` |
| `elife-16962-fig16-data2-v1.xlsx` (gap-junction matrix) | https://cdn.elifesciences.org/articles/16962/elife-16962-fig16-data2-v1.xlsx | `b863aa4e45d423bdf3b6ac8cb6125fbd` |

**What the matrices hold.** The matrix entries are cumulative contact depths in micrometres: the number of sections in which a synaptic profile was seen, times the section thickness, summed over every synapse of the pair. The paper uses this depth as its proxy for synaptic strength. **Per-pair synapse counts are not published.** Edges therefore carry `depth_um`, and weights are linear in depth. The paper's totals (177 CNS neurons; 6618 synapses of more than one section, 1772 of them neuromuscular; 1206 gap junctions) are per-cell counts that the matrices do not resolve per pair.

## 2. Converter (`ciona-connectome`, Rust)

```bash
cargo build --release -p ciona-tadpole --bin ciona-connectome
target/release/ciona-connectome convert --raw RAW_DIR \
  --assumptions configs/connectomes/ciona_ryan2016_v1.json --out OUT_DIR
target/release/ciona-connectome shuffle --input OUT_DIR/ciona_ryan2016.ciona-ryan2016-kourakis2019-v1.sparse.json \
  --seed 1 --output OUT_DIR/ciona_shuffled_s1.sparse.json
```

The crate is `tools/ciona-tadpole`. Its xlsx reader (`src/xlsx.rs`) reads the ZIP central directory, inflates parts with `flate2`, checks CRCs and bounds every size; it needs no new dependency. The converter writes two documents in `aarnn-explorer-sparse-v1`:

- `ciona_ryan2016.structural.sparse.json`: every chemical edge, the unknown-sign ones as unknown; imports as `structural-only`;
- `ciona_ryan2016.<assumption_version>.sparse.json`: executable; imports as `declared-cold-start`;

plus a conversion report with every count, exclusion and name reconciliation.

### Neurons

- **IDs.** Exact matrix labels (`pr1`, `MN2L`, `Ant1`, `coronet3`, `pns7`, `ATEN2`, `pna`, numbered cells such as `96`).
- **Reconciliation.** Labels differ between tables, and each difference is recorded on the cell:
  - gap matrix `Cor1`, `165`/`166`, `BPN1`/`BPN2` map to `coronet1`, `NeckNL`/`NeckNR` and `90`/`92` (BPN by ascending order, unverified);
  - Figure 3 `Antenna 1`, `pr-a`, `prIII-6`, `mt1`, `99`/`109` map to `Ant1`, `pra`, `lens6`, `midtail1`, `Em2`/`Em1`;
  - Figure 3 cells 95/102/115 map to `aaIN1-3` (by ascending order, unverified).
- **Cell types.** From Figure 3 (CNS) or the Figure 1 key (PNS: RTEN `pns*`, aATEN `ATEN1-4`, pATEN `pna pnb pnc pnf`, DCEN `pnh pnu pnx`; BTN). 22 cells appear in a matrix but in neither table; they are typed `unclassified`.
- **Positions.** Figure 3 soma X, Y (section plane) and Z (series depth, anterior to posterior), in um, `position_kind = "measured"` (180 cells). Cell 13 is listed at Z = 72 um in the anterior brain vesicle, out of line with its region; it is used as given and flagged.
- **Roles.** Receptor cells (photoreceptors, antenna cells, coronet cells, PNS and bipolar tail neurons) stay **hidden** cells under their own IDs, so their synapses and gap junctions are kept: the native format gives sensory channels no inputs, and photoreceptors receive many synapses. Each receptor cell is driven by one transducer channel `in.<cell>` (role `sensory`), bound to a body sensor. The four pooled tail-muscle columns `mul`, `mulm` (left) and `mur`, `murm` (right) are the **outputs**; the ten motor neurons reach them only through their published neuromuscular contacts.

| | Count |
|---|---|
| network cells (hidden + muscle outputs) | 233 + 4 |
| of which in Figure 3 (CNS) | 180 |
| receptor cells (= transducer channels) | 82 (PR-I 23, PR-II 7, PR-III 7, antenna 2, coronet 14, RTEN 13, aATEN 4, pATEN 4, DCEN 3, other PNS 1, BTN 4) |
| motor neurons | 10 (MN1-5, left and right) |

### Edges

| | Pairs | Depth (um) |
|---|---|---|
| chemical, cell to cell (no autapses, no basal lamina) | 3003 | |
| - signed (executable) | 1769 | 928.3 |
| - unknown sign (excluded from the executable network) | 1221 | 456.0 |
| - neuromuscular (MN to muscle column) | 13 | 442.4 |
| electrical (gap junctions, symmetric) | 428 | 317.5 |
| left out: chemical autapses / gap self-contacts / entries onto basal lamina | 20 / 8 / 82 | |

Ten gap pairs are listed in both orders in the matrix; their depths are summed.

### Signs (Kourakis et al. 2019)

| Transmitter | Cells | Evidence in the text |
|---|---|---|
| glutamate (+) | PR-I except PR-9/PR-10; Ant1, Ant2; RTEN, aATEN, pATEN, DCEN | PR-Is "exclusively glutamatergic" with two exceptions; VGLUT in both antenna cells and in epidermal sensory neurons |
| GABA (-) | PR-9; PR-II (PR-b, PR-e VGAT-only; the rest VGAT with VGLUT in a subset); Em1, Em2; AMG1-4, 6, 7; pr-AMG RNs (class majority 5/8); AntRNs (class majority 8/10) | registration of in situ data to the connectome |
| GABA + glutamate (treated as -) | PR-10 | co-expression; GABA-dominant in Kourakis's disinhibitory model |
| acetylcholine (+) | prRNs; AMG5; MGIN, ddN, MN | VACHT/AMPAR relay neurons identified as prRNs; VACHT block of the ventral MG |
| glycine (-) | ACIN1L, ACIN2L, ACIN2R | glycinergic ACINs (Nishino et al. 2010, cited) |
| unknown | 127 cells, 96 of them presynaptic | BVINs, PNINs, coronet cells, PR-III, other relay classes, BTN, midtail, PMGN, NeckN, unclassified |

Cells of unknown transmitter keep their gap junctions; their chemical outputs are excluded (assumption `unknown_sign = "exclude"`). The per-cell relay predictions (Kourakis Fig. 3d) are a heat map, not a table, so the relay classes take the class majority that the text reports.

### Dynamics (`assumption_version = "ciona-ryan2016-kourakis2019-v1"`)

`configs/connectomes/ciona_ryan2016_v1.json` declares, and the converter writes into `dynamics`:

- weights: 1.5 x depth for chemical edges, glycinergic edges x6; 0.3 x depth for neuromuscular edges; 0.005 x depth gap conductance; transducer weights 5 (light, pressure, touch) and 2 (gravity);
- cells: graded (non-spiking) cells for receptors, interneurons and muscles (10 ms), with active dendrites, adaptive thresholds, homeostasis, neuromodulation and short-term plasticity off; the motor-ganglion cells (MN, MGIN, ACIN, ddN) are Izhikevich chattering (CH) cells, the MGINs with a tonic drive of 10, standing for the autonomous motor activity of Kourakis et al.'s disinhibition model.

How the MG values were chosen (open-loop `ciona-sim probe` sweeps, section 4): depth-proportional gap conductance synchronised the two sides through the MGIN1L-MGIN1R junction (7.4 um; removing only that junction in a diagnostic copy turned in-phase bursting into antiphase), and the crossed glycinergic inhibition is what makes ascidian swimming alternate (Nishino et al. 2010). No setting in the sweeps produced clean alternation; the chosen one gives rhythmic, partly alternating bursts.

## 3. Body and environment (`ciona_tadpole`)

- **Generator.** `scripts/embodiment_ciona.py` (run with the pinned MuJoCo 3.17 Python environment, `--network` = a converted document, `--check` verifies) writes `sim/content/embodiments/generated/ciona_tadpole.{xml,json,config.json}`. It reuses `embodiment.py`'s base world, element and digest helpers but has its own entry point (section 8).
- **Scale.** A 1 mm larva cannot run in SI metres: segment inertias fall below MuJoCo's mjMINVAL. Lengths are x50 (a 1.02 mm larva becomes a 0.051 m body) and time is not scaled, so tail-beat frequency and the network's 1 ms tick stay real. Velocities then scale by 50, so the water's viscosity is raised by 50^2 (1.07e-3 to 2.7 Pa s), which keeps the larva's Reynolds number (about 1 to 30, the ascidian-larva regime; McHenry et al. 2003). The viscous time constant (~2 ms) is scale-invariant, so the step is 0.5 ms with MuJoCo's implicit integrator.
- **Fluid.** MuJoCo's ellipsoid fluid model on every segment (viscous and quadratic drag, added-mass, Kutta lift and Magnus terms), sea water 1025 kg/m^3, larva 1050 kg/m^3 (slightly negatively buoyant), trunk centre of mass 10 % of its height ventral.
- **Mechanics.**
  - trunk: ellipsoid 0.30 x 0.17 x 0.20 mm (real), the free root;
  - tail: 8 segments (0.72 mm), yaw hinges with notochord stiffness 2e-3 N m/rad and armature 2e-9 kg m^2 (the water's added rotational inertia, rho pi h^2 l^3 / 3);
  - fins: height tapering from 0.12 to 0.05 mm, twisted 0.12 rad about the body axis.
- **Muscles.** One torque motor per joint (gear 2.4e-3 N m, profile 1.0 to 0.4 from base to tip). A joint's command is `0.5 (mul + mulm) - 0.5 (mur + murm)`, low-passed with 20 ms. Muscle excitation spreads posteriorly through the gap-junction-coupled muscle cells (Bone 1992, cited by Ryan et al.), so joint k receives the band command k x 2.5 ms later (actuator field `conduction_delay_s`, applied by the closed loop).

  Calibration with a programmed 30 Hz beat (`calib2.py` sweep, 2 s):

  | Notochord (N m/rad) | Gear scale | Path speed | Tail-tip excursion | Stable |
  |---|---|---|---|---|
  | 3e-4 | x250 | 1.2-2.8 BL/s | 0.14-0.23 BL | yes |
  | 2e-3, armature 1e-9 | x500 | 3.0 BL/s | 0.25 BL | yes |
  | 2e-3, armature 2e-9 | x1000 | 5.9 BL/s | 0.42 BL | yes |
  | 2e-3, armature 1e-12 | x250 | | | no (step instability) |

  The chosen gear (x600) gives the network's partial activations a few body lengths per second at best. Without the conduction delay the same beat made almost no thrust (a standing wave); with 2.5 ms per segment the wave travels.
- **Sensors.** One per receptor cell, in transducer order, bound by the record's `neural_sensory_names`:
  - **ocellus** (`legacy-light`, new): irradiance from the scene lamp through a pigment-cup acceptance cone on the right of the brain vesicle, axis tilted by each photoreceptor's outer-segment direction (Figure 3 `osa`/`osp`/`osd`). PR-I report sustained darkness (`dark`: ciliary photoreceptors hyperpolarise to light), PR-II an OFF transient (`off`: relative dimming below a 150 ms adapted level, the dimming circuit), PR-III sustained darkness;
  - **otolith** (`legacy-gravity`, new): gravity in trunk axes on a ventral (Ant1) and a ventral-right (Ant2) axis, 0.5 + 0.5 cos;
  - **coronet cells** (`legacy-depth`): water depth (hydrostatic pressure, the function once proposed for them);
  - **touch** (`legacy-contact` regions): RTENs on the left or right rostral trunk, ATENs on the dorsal trunk, DCENs and bipolar tail neurons on tail segments.
- **Environment.** A 0.4 m (8 mm real) sea-water column with glass walls; the surface at 0.4 m; a point lamp (`point-lamp-v1`: position, intensity, ambient 0.15, piecewise-constant schedule) at the +x wall; gravity; touch either by contact with the walls or as a virtual 30 ms stimulus of the touch receptors (the closed loop's touch trials).
- **New engine code** (additive): `Scene.light` (`LightSource`) and `Sensor.tau_s` in `crates/aarnn-embodiment`; `legacy-light` and `legacy-gravity` in `adapters/mujoco/src/legacy.rs`.

## 4. Network behaviour (open loop)

OPENLOOP_PLACEHOLDER

## 5. Contracts

CONTRACTS_PLACEHOLDER

## 6. GNAT analysis and reduction

GNAT_PLACEHOLDER

## 7. Controls

CONTROLS_PLACEHOLDER

## 8. Limitations and open issues

LIMITS_PLACEHOLDER

## 9. Reproduction

REPRO_PLACEHOLDER
