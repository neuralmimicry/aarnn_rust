# Ciona tadpole larva: a real connectome in a simulated body, and its GNAT reduction

This study drives a simulated *Ciona intestinalis* tadpole larva with the larva's published connectome and asks whether the explorer's GNAT-guided reduction keeps its behaviour. Everything here is simulated. The connectome is real; the cell dynamics, the transducers and the body are declared engineering assumptions, so a preserved behaviour is a property of this model, not of the animal. The living plan is [docs/execplans/ciona-tadpole.md](../execplans/ciona-tadpole.md).

## Results in brief

| Question | Answer |
|---|---|
| Does the connectome drive the body? | Yes, weakly. Under the declared dynamics v1 the motor ganglion bursts at ~12 Hz and the tail beats; the larva swims ~1 body length per second while sinking head-down. The beats only partly alternate (antiphase index -0.45). Shadow, touch, light-direction and tilt inputs change the motor pattern by 5-15 % in open loop; in the body there is no reliable shadow, touch, phototactic or gravitactic response. |
| What did GNAT-guided reduction remove? | 68 of 233 hidden cells (29 %): 66 verified-inert cells (no path to a muscle, almost all of unknown transmitter) plus `70` (BVIN) and `AMG1`. That is 2 of the 167 cells that can influence a muscle (1.2 %), against 4 of 143 (2.8 %) for the designed fly circuit. Synapses 2292 to 2139 (-6.7 %), state bytes -46 %. |
| Is behaviour preserved? | The open-loop contract passes on the locked split; the exported bundle reproduces its validation. In the body the reduced network matches the full network in 26 of 28 trial-seeds; the 2 failures are touch-response latencies at the noise level. |
| Was the search the limit? | Yes. Every searched proposal passed, and the budget (100) stopped it. Removing all 105 individually dispensable cells at once (45 %) passes the development seeds but fails the locked validation on the otolith roll tasks, so this union is not a valid reduction. A larger budget might find a valid one between 165 cells (validated) and 128 (this union, invalid). |
| Controls | Random reductions of the same size: 0 of 5 pass (uniform), 0 of 5 pass (inert + 2 random). Degree-preserving shuffles: 0 of 11 tasks, rhythm lost in the body. Paralysed body: passes 11 of 28 closed-loop trial-seeds, exposing the gravity and lamp measures as non-discriminating. |
| Biological validity | Not assessed. The transmitters of 127 cells are unknown, dynamics and body are declared assumptions, and the contract compares the model with itself. |

## 1. Data and provenance

- **Connectome.** Ryan K, Lu Z, Meinertzhagen IA (2016). The CNS connectome of a tadpole larva of *Ciona intestinalis* (L.) highlights sidedness in the brain of a chordate sibling. eLife 5:e16962, DOI 10.7554/eLife.16962. Licence CC BY 4.0 (copyright Ryan et al.).
- **Transmitters.** Kourakis MJ et al. (2019). Parallel visual circuitry in a basal chordate. eLife 8:e44753, DOI 10.7554/eLife.44753. Licence CC BY 4.0.
- **Not used.** The PNS paper (Ryan, Lu and Meinertzhagen 2018, J Comp Neurol, DOI 10.1002/cne.24353) is closed. PNS cells enter only as they appear in the 2016 matrices and its Figure 1 cell-type key.
- **Archive.** `qc01:/home/srv-archive/connectomes/ciona_ryan2016/` holds the seven eLife source-data workbooks (3.37 MB, `raw/`), the five Kourakis 2019 source files (`kourakis2019/`), both article records, `SOURCE.md` (citations, licences, URLs), `MD5SUMS`, `SHA256SUMS` and `download.log`. `derived/` holds the converted documents, the report and the shuffles (with `SHA256SUMS`), and `study-2026-11-28/` holds the explorer projects, the exported bundle, the reduced network and every closed-loop battery and score. Nothing from the datasets is committed.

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
- **Scale.** A 1 mm larva cannot run in SI metres: segment inertias fall below MuJoCo's mjMINVAL. Lengths are x50 (a 1.02 mm larva becomes a 0.051 m body) and time is not scaled, so tail-beat frequency and the network's 1 ms tick stay real. Velocities then scale by 50, so the water's viscosity is raised by 50^2 (1.07e-3 to 2.7 Pa s), which keeps the larva's Reynolds number (about 1 to 30, the ascidian-larva regime; McHenry et al. 2003). The viscous time constant (~2 ms) is scale-invariant; MuJoCo's implicit integrator (fluid-force velocity derivatives included) keeps a 2 ms step stable, one physics step per 2 ms network frame as every adapter assumes.
- **Fluid.** MuJoCo's ellipsoid fluid model on every segment (viscous and quadratic drag, added-mass, Kutta lift and Magnus terms), sea water 1025 kg/m^3, larva 1050 kg/m^3 (slightly negatively buoyant), trunk centre of mass 10 % of its height ventral.
- **Mechanics.**
  - trunk: ellipsoid 0.30 x 0.17 x 0.20 mm (real), the free root;
  - tail: 8 segments (0.72 mm), yaw hinges with notochord stiffness 2e-3 N m/rad and armature 2e-9 kg m^2 (the water's added rotational inertia, rho pi h^2 l^3 / 3);
  - fins: height tapering from 0.12 to 0.05 mm, twisted 0.12 rad about the body axis.
- **Muscles.** One torque motor per joint (gear 2.4e-3 N m, profile 1.0 to 0.4 from base to tip). A joint's command is `0.5 (mul + mulm) - 0.5 (mur + murm)`, low-passed with 20 ms. Muscle excitation spreads posteriorly through the gap-junction-coupled muscle cells (Bone 1992, cited by Ryan et al.), so joint k receives the band command k x 2 ms later (actuator field `conduction_delay_s`, applied by the closed loop; 14 ms base to tip).

  Calibration with a programmed 30 Hz beat (a scratch MuJoCo-Python sweep, 2 s, at a 0.5 ms step and 2.5 ms per segment, before the step became 2 ms):

  | Notochord (N m/rad) | Gear scale | Path speed | Tail-tip excursion | Stable |
  |---|---|---|---|---|
  | 3e-4 | x250 | 1.2-2.8 BL/s | 0.14-0.23 BL | yes |
  | 2e-3, armature 1e-9 | x500 | 3.0 BL/s | 0.25 BL | yes |
  | 2e-3, armature 2e-9 | x1000 | 5.9 BL/s | 0.42 BL | yes |
  | 2e-3, armature 1e-12 | x250 | | | no (step instability) |

  - **Chosen gear (x600).** It gives the network's partial activations a few body lengths per second at best.
  - **The delay makes the wave travel.** Without the conduction delay the same beat made almost no thrust (a standing wave).
  - **Re-checked at the final 2 ms step.** The beat is stable: 2.6-3.5 BL/s path with 2 ms per segment, 1.1 BL/s without delay, tip excursion 0.29-0.32 BL.
- **Sensors.** One per receptor cell, in transducer order, bound by the record's `neural_sensory_names`:
  - **ocellus** (`legacy-light`, new): irradiance from the scene lamp through a pigment-cup acceptance cone on the right of the brain vesicle, axis tilted by each photoreceptor's outer-segment direction (Figure 3 `osa`/`osp`/`osd`). PR-I report sustained darkness (`dark`: ciliary photoreceptors hyperpolarise to light), PR-II an OFF transient (`off`: relative dimming below a 150 ms adapted level, the dimming circuit), PR-III sustained darkness;
  - **otolith** (`legacy-gravity`, new): gravity in trunk axes on each antenna cell's axis, 0.5 + 0.5 cos. The axes point from the otolith towards the two somata (Figure 3: Ant1 on the ventral midline, Ant2 ventral-right and 12 um posterior): Ant1 ventral and 35 degrees anterior, Ant2 ventral-right and 35 degrees posterior. A first version without the anterior-posterior components could not tell head-up from head-down (identical open-loop responses), and was replaced before any reported run;
  - **coronet cells** (`legacy-depth`): water depth (hydrostatic pressure, the function once proposed for them);
  - **touch** (`legacy-contact` regions): RTENs on the left or right rostral trunk, ATENs on the dorsal trunk, DCENs and bipolar tail neurons on tail segments.
- **Environment.** A 0.4 m (8 mm real) sea-water column with glass walls; the surface at 0.4 m; a point lamp (`point-lamp-v1`: position, intensity, ambient 0.15, piecewise-constant schedule) at the +x wall; gravity; touch either by contact with the walls or as a virtual 30 ms stimulus of the touch receptors (the closed loop's touch trials).
- **New engine code** (additive): `Scene.light` (`LightSource`) and `Sensor.tau_s` in `crates/aarnn-embodiment`; `legacy-light` and `legacy-gravity` in `adapters/mujoco/src/legacy.rs`.

## 4. Network behaviour

### Choosing the dynamics

The motor-ganglion dynamics were chosen with `ciona-sim probe`: lit resting pose, 600-800 ms, left (`mul + mulm`) and right (`mur + murm`) drive, the antiphase index (-corr(L, R)) and active cells. About 40 variants were swept.

| Variant | Outcome |
|---|---|
| all cells graded (first draft) | receptors and the GABAergic antenna relay neurons active; MG silent; no muscle drive |
| MN/MGIN/ACIN/ddN chattering (CH), MGIN tonic 10, otolith gain 5 | left bursts at ~10 Hz; right side held down by AntRN inhibition, which the connectome routes mainly to the right MG (AntRN to MGIN1R/2R -17/-23 um x sign, against -6/-8 on the left) |
| as above, otolith gain 2 | both sides burst at ~10 Hz, in phase (antiphase -0.76) |
| glycine x1-25, gaps 0-0.02/um, presets RS/FS/IB/LTS/TC, adaptive thresholds, graded ACIN followers | antiphase between -0.8 and +0.2; never clean alternation; RS/FS ACINs barely fire |
| diagnostic: one gap junction (MGIN1L-MGIN1R, 7.4 um) removed | antiphase +0.34: depth-proportional gap coupling is what synchronises the sides |
| **chosen (v1)**: CH MG cells, MGIN tonic 10, glycine x6, gaps 0.005/um, otolith gain 2 | rhythmic bursting, mostly in phase with alternating episodes (antiphase -0.45, 11-12 Hz) |

### Full-network responses (explorer baseline, development split)

Mean left and right muscle drive over the response window, and the sign of left-minus-right in the fifteen 20 ms bins (`L`/`R` when one side leads by > 0.1, `.` otherwise):

| Task | Left | Right | L - R | 20 ms bins from onset |
|---|---|---|---|---|
| rest-lit | 0.406 | 0.536 | -0.130 | `R..R...RL.RRL.R` |
| turn-away | 0.372 | 0.494 | -0.122 | `R..RL..RL..RL.R` |
| dark | 0.435 | 0.512 | -0.078 | `RRRLLRRLLRRLLRR` |
| shadow | 0.411 | 0.529 | -0.118 | `R..RLL.RRL.RR..` |
| head-down | 0.431 | 0.563 | -0.132 | `RR.RR...L.RRL.L` |
| head-up | 0.389 | 0.539 | -0.150 | `RR.RL..RL..RL.R` |
| roll-left | 0.430 | 0.525 | -0.096 | `RR.RL.RRL.LLRRL` |
| roll-right | 0.412 | 0.551 | -0.139 | `RR.RR...RRR.LRR` |
| touch-trunk-left | 0.370 | 0.501 | -0.131 | `...R...R..RRL.R` |
| touch-trunk-right | 0.388 | 0.477 | -0.089 | `...RL..R...R..L` |
| touch-tail | 0.394 | 0.462 | -0.068 | `R..RL..R..RR..L` |

- **Pattern.** The network beats at ~12 Hz with a right-side bias. Darkness gives the most regular left/right alternation (`RRLL` every ~80 ms). The two sides still co-activate within a beat.
- **Inputs change it, modestly.** Every stimulus changes the window means by 5-15 % and shifts the beat pattern. That is enough for the contract to tell the conditions apart; it is not a strong behavioural response.

### Full-network behaviour in the body (closed-loop battery, 4 seeds)

| Trial | Beat (Hz) | Antiphase | Path (BL/s) | dz (BL in 4 s) | Up-heading | Event response |
|---|---|---|---|---|---|---|
| swim | 11.6 | -0.46 | 0.97 | -1.23 | -0.91 | |
| shadow | 11.6 | -0.48 | 0.94 | -1.22 | -0.91 | activity after/before 0.92/0.92; onset within 500 ms in 1 of 4 seeds |
| phototaxis | 11.6 | -0.46 | 0.97 | -1.23 | -0.91 | lamp heading -0.15 +- 0.29 |
| gravity-up | 11.7 | -0.40 | 1.04 | -1.18 | -0.48 | |
| gravity-down | 12.0 | -0.40 | 1.03 | -1.09 | -0.96 | |
| touch-trunk | 11.4 | -0.43 | 0.99 | -1.24 | -0.91 | 0.92/0.90; onset in 2 of 4 seeds |
| touch-tail | 11.3 | -0.44 | 0.99 | -1.23 | -0.91 | 0.92/0.91; onset in 1 of 4 seeds |

- **The body swims a little.** It beats its tail (path ~1 BL/s against 0.26 BL/s for a paralysed body, section 7) while sinking head-down.
- **No reliable responses.** It shows no reliable shadow or touch response, and no phototaxis: lamp heading stays near zero with a large spread between seeds.
- **Vertical motion is mostly passive.** Head-down starts sink less than head-up ones, as in the paralysed control. The full network's tail beats are what separate its swimming from passive sinking.

## 5. Contracts

Two contracts, both relative to the full network: the explorer's open-loop contract decides the reduction, and the closed-loop battery checks the result in the body.

### Open loop: `examples/explorer/tasks/ciona_open_loop.toml`

Generated by `ciona-sim suite` (Rust) from the body record. Every stimulus is what the body's own sensors read at a static pose (`closed_loop::pose_sensors`), so the open-loop channels carry body-consistent values. All tasks are 800 ms, from a cold start with frozen plasticity, with a 4 ms onset jitter; development seeds 1-2, locked-validation seeds 101-104.

| Task | Behaviour | Stimulus (from 300 ms unless stated) |
|---|---|---|
| rest-lit | swimming (spontaneous tail beats) | larva lit from its right (ocellus side), upright, mid-depth, throughout |
| turn-away | phototaxis (directional PR-I input) | PR-I/PR-II/PR-III channels change to the larva turned away from the lamp |
| dark | swimming in darkness | lamp off throughout |
| shadow | shadow response | lamp dims to 0.2; PR-I/PR-III darken; PR-II carry the OFF transient (150 ms adaptation) in 50 ms steps |
| head-down, head-up, roll-left, roll-right | gravitaxis (otolith) | antenna-cell channels change to the tilted pose |
| touch-trunk-left, touch-trunk-right, touch-tail | touch response | 30 ms touch of the left or right RTENs, or of every tail touch receptor |

Measures, per muscle output (`mul`, `mulm`, `mur`, `murm`): the mean activation over the response window, within 10 % + 0.02 of the full network, and fifteen 20 ms bins over the first 300 ms of the response, within 25 % + 0.05. The bins make the tail-beat pattern (left/right timing at ~12 Hz) part of the contract, not only its vigour. Every task must pass on every seed (paired with the full network's trial of the same seed); a quiescent candidate fails.

### Closed loop: `ciona-sim battery` and `ciona-sim score`

Seven trial kinds x 4 seeds x 4 s in the body (`tools/ciona-tadpole/src/battery.rs`). The seed sets the start heading; every network sees the same start poses. A candidate passes a trial-seed when every measure is within tolerance of the full network's:

| Trial | Behaviour | Measures (tolerance) |
|---|---|---|
| swim | swimming with tail beats | beat frequency (25 % + 1 Hz), left/right antiphase index (+-0.2), path speed (25 % + 0.1 BL/s) |
| shadow | shadow response (lamp to 0.2 at 2 s) | activity after/before (25 % + 0.1), beat frequency after (25 % + 1 Hz) |
| phototaxis | orientation to the lamp | mean heading toward the lamp, second half (+-0.2); approach (25 % + 0.2 BL) |
| gravity-up, gravity-down | gravitaxis (start 57 degrees head-up / head-down) | vertical displacement (25 % + 0.2 BL), mean up-heading, second half (+-0.2) |
| touch-trunk, touch-tail | touch response (30 ms touch at 2 s) | latency to the first L/R imbalance > 0.1 (+-20 ms), path in the following 1 s (25 % + 0.1 BL) |

Beat frequency counts sign changes of the smoothed left-minus-right drive; the antiphase index is -corr(L, R) (+1 strict alternation, -1 strict synchrony).

## 6. GNAT analysis and reduction

Profile `configs/explorer/ciona.toml`: `effective-delivery-graded-v1` (the network mixes graded and spiking cells), tau 5 ms, development-calibrated threshold, deterministic beam (budget 100, width 2), neuron removal only, I/O protected, 6 single-thread workers.

### GNATs of the full network (development split, 22 traces)

| Measure | Value |
|---|---|
| GNATs per trial | 25.4 |
| mean / max causal depth (edges) | 17.6 / 477 |
| depth per participating neuron | 0.64 |
| cells participating per trial | 158 of 233 |
| hidden cells never in a GNAT | 101 |
| threshold calibration | `uncertain` (the time-shifted control already exceeds 10 % of the real edges in the strongest bin); the default threshold 0.0067 is kept |

The motor ganglion bursts continuously, so at tau 5 ms a trial's activity is a few very large threads (mean size ~500 events): one long thread per trial runs through the MG rhythm. At tau 2.5 ms the same traces split into ~980 GNATs of ~11 events (sensitivity table of the analysis record). GNAT participation is therefore a coarse ranking signal here. The single-ablation screen (each cell removed alone, scored on the full contract) does most of the work.

### Search

| Step | Result |
|---|---|
| 1. revalidate the full network (development) | pass |
| 2. verified-inert cells (no chemical or electrical path to any muscle) | 66 removed together, pass |
| 3. single-ablation screen of the other 167 cells | 39 individually dispensable, 128 essential (70 of them fail all 11 tasks alone) |
| 4. beam, round 2 (inert + one of the 39) | 39 of 39 pass |
| 4. beam, round 3 (inert + two of the 39) | 60 of 60 evaluated pass; the 100-proposal budget ends the search |
| selection (minimum state bytes) | candidate `94e2f88c92c3`: inert + `70` + `AMG1` |
| locked validation (seeds 101-104) | reference agreement and behavioural preservation **passed**; biological validity not assessed |
| export + clean-process `verify-bundle` | re-import ok, reproduces its validation (`status: validated`) |

### What was removed

| | Hidden cells | Synapses (chemical + electrical, incl. I/O) | State bytes (proxy) | Step latency (this host) |
|---|---|---|---|---|
| full network | 233 | 2292 | 2 080 608 | 2.30 ms |
| GNAT-reduced candidate | 165 (-68, -29 %) | 2139 (-153, -6.7 %) | 1 114 464 (-46 %) | 0.59 ms |

The latency was measured under very different host load (load average ~50 for the intact runs, lower later), so it is not a valid comparison. The state-byte proxy falls with the square of the dense hidden layer.

- **The 66 verified-inert cells** are 16 BVINs, 15 unclassified cells, 14 coronet cells, all 7 PR-III, 3 RTENs, NeckNL/NeckNR, vacIN1/vacIN2, and PNIN, prIN, ambiguous, PMGN2, midtail7, pnw and pnx (one each). 62 of them have no transmitter in Kourakis et al. 2019, so their chemical outputs were never in the executable network; the other 4 are glutamatergic PNS cells whose targets are all unknown-sign cells. Their removal is provably output-neutral **under assumption v1**. It says nothing about the cells' biological role: it is a consequence of the missing transmitter data.
- **The two searched removals** are `70` (a coronet-associated BVIN, unknown transmitter, so gap junctions only) and `AMG1` (GABAergic ascending MG interneuron, Kourakis 2019). The 39 individually dispensable cells are mostly BVINs (13), unclassified (6), PNINs (5), apical trunk epidermal neurons (aATEN 4, pATEN 4), DCEN (2) and single AMG, BPIN, MTN, RTEN and PR-II cells.

### Against the designed fly circuit

- **The fly.** In VX-001 the same explorer removed 4 of 143 hidden cells (2.8 %) from the designed *Drosophila* circuit, under a learned-state contract.
- **The Ciona larva.** Here it removed 68 of 233 (29 %), or **2 of the 167 cells that can influence a muscle (1.2 %)** once the 66 provably inert cells are set aside. Measured that way, the real connectome under declared dynamics is about as incompressible as the designed fly circuit.
- **A budget limit, not a functional one.** Every searched proposal passed (39 singles, 60 pairs), so the 100-proposal budget, not function, stopped the search. The union test in section 7 asks how far removal can actually go.

### Depth

`aarnn-explorer depth-report`, development split, 22 trials each:

| Network | Hidden | GNATs per trial | Mean depth | Max depth | Depth per participating neuron | Max participating |
|---|---|---|---|---|---|---|
| full | 233 | 25.4 | 17.6 | 477 | 0.64 | 170 |
| GNAT-reduced | 165 | 4.3 | 129.3 | 477 | 1.59 | 127 |

- **The deepest chain is unchanged** (477 edges, the motor-ganglion thread).
- **Mean depth rises only arithmetically.** The removed cells (PR-III, coronet and BV cells, among others) produced many short threads of their own; without them, almost every remaining event belongs to the long MG thread. That is a change in the mix of threads, not added computation depth.

## 7. Controls

### Paralysed network (calibrates the closed-loop battery)

The full network with all ten motor neurons ablated (`derive --interventions`): the body is passive and sinks head-down.

Scored against the full network (`ciona-sim score`), trial-seeds where the measure passes, out of 4:

| Trial | Measure | Paralysed passes | Discriminates? |
|---|---|---|---|
| swim | beat frequency / antiphase / path speed | 0 / 0 / 0 | yes |
| shadow | activity ratio / beat frequency after | 0 / 0 | yes |
| touch-trunk, touch-tail | path in the 1 s after touch | 0, 0 | yes |
| touch-trunk, touch-tail | response latency | 2, 3 | no: the full network rarely responds either |
| phototaxis | lamp heading / approach | 3 / 4 | no |
| gravity-up, gravity-down | vertical displacement / up-heading | 4 / 4 each | no |

The paralysed network passes 11 of 28 trial-seeds. The battery therefore tests the motor pattern and vigour (swimming, and the motor activity around the shadow and touch events). It cannot test phototaxis or gravitaxis, because the full network's vertical motion and lamp heading are those of a passive body. For gravitaxis and phototaxis only the open-loop contract (otolith and photoreceptor input to motor output) is informative.

### Random reductions of the same size

Explorer `experiment` in a separate project (`target/ciona-controls`, same source and contract, development split). Plans come from `ciona-sim random-plan` with seeds 1-5. The intact and sham controls reproduce the intact verdict, and the source is unchanged. Two families of the candidate's size (k = 68, and k = 67 as a sensitivity check):

| Family | k | Seeds passing the contract | Tasks failed per seed |
|---|---|---|---|
| A: k cells uniformly from all 233 | 68 | **0 / 5** | 11, 11, 11, 11, 11 |
| A | 67 | 0 / 5 | 11, 11, 11, 11, 11 |
| B: the 66 inert cells + (k - 66) random others | 68 | **0 / 5** | 11, 1, 11, 11, 11 |
| B | 67 | 1 / 5 | 11, 0, 1, 11, 9 |

- **Random reductions fail.** A random reduction of the candidate's size never keeps the contract. Even after the free removal of the inert cells, adding two random cells fails in every seed, and adding one fails in 4 of 5.
- **The screen is what finds them.** The GNAT-guided search found a passing pair at once, because its single-ablation screen picks the 39 cells that are individually dispensable; 128 of the 167 are not.

### How far removal goes: the union of all individually dispensable cells

The 66 inert cells and all 39 individually dispensable cells were removed together (105 of 233 cells, 45 %) as one `experiment` intervention. It **passes the development split but fails the locked validation** (seeds 101-104) on `roll-left` and `roll-right`, the otolith tasks. Cells that are dispensable one at a time are not jointly dispensable. That is why the optimiser revalidates every cumulative removal, and why selection and validation use disjoint seeds. In the body the union keeps swimming (11.6 Hz) but passes 21 of 28 trial-seeds, losing the touch-window measures.

### Every network in the body

Closed-loop battery scored against the full network (7 trials x 4 seeds = 28 trial-seeds; 11 of them pass even for a paralysed body):

| Network | Cells removed | Open-loop contract | Closed-loop trial-seeds passed | Swim beat / path |
|---|---|---|---|---|
| full | 0 | reference | 28 | 11.6 Hz / 0.97 BL/s |
| **GNAT-reduced** (validated) | 68 | pass (development and locked) | **26** (2 touch-trunk latencies) | 11.5 Hz / 0.97 BL/s |
| union (inert + 39 dispensable) | 105 | pass (development), **fail (locked: roll-left, roll-right)** | 21 | 11.6 Hz / 1.06 BL/s |
| random B, k = 68, seed 2 (inert + 2) | 68 | fail (1 task) | 27 | 11.6 Hz / 0.97 BL/s |
| random A, k = 68, seed 1 (uniform) | 68 | fail (11 tasks) | 20 | 11.0 Hz / 0.98 BL/s |
| shuffled, seeds 1 / 2 / 3 | 0 (rewired) | fail (11 tasks) | 12 / 9 / 3 | 0.6, 0.1, 0 Hz |
| paralysed (MNs ablated) | 10 MNs | not run | 11 | 0 Hz / 0.26 BL/s |

- **The closed loop is coarser than the open-loop contract.** It measures swimming vigour and rhythm, and motor activity around events. A random reduction that misses the motor ganglion keeps those, and passes most closed-loop trials while failing the open-loop contract.
- **The open-loop contract is the strict test.** It sees the 20 ms beat pattern under every sensory condition. The GNAT-reduced network passes it on the locked split; no random reduction of its size does.
- **What breaks swimming.** The shuffled connectomes and the paralysed body do lose swimming in the closed loop.

### Degree-preserving shuffled connectome

`ciona-connectome shuffle` (seeds 1-3):

- **What is shuffled.** Directed double-edge swaps of the 1769 signed interneuronal chemical edges (10 swaps per edge), and undirected swaps of the 428 gap junctions.
- **What is preserved.** Every cell keeps its in- and out-degree, its out-strength and its sign, and its gap degree. The transducer and neuromuscular edges are kept, so the body interface is unchanged.
- **How it is scored.** Against the full network's contract with the explorer's own oracle (`ciona-sim contract`, which calls `aarnn_explorer::tasks::evaluate` with the full network as the reference).

| Shuffle seed | Open-loop contract (development) | Closed-loop trial-seeds passed (of 28) | Closed-loop swim: beat, path |
|---|---|---|---|
| 1 | 0 of 11 tasks, 0 of 22 trials | 12 | 0.56 Hz, 0.62 BL/s |
| 2 | 0 of 11, 0 of 22 | 9 | 0.12 Hz, 0.76 BL/s |
| 3 | 0 of 11, 0 of 22 | 3 | 0.00 Hz, 1.05 BL/s |
| full network | (reference) | 28 | 11.6 Hz, 0.97 BL/s |

- **Wiring, not degree statistics.** Shuffled connectomes stay active (none is quiescent) but lose the motor rhythm entirely. They fail every open-loop task and every swim, shadow and touch trial; their closed-loop passes are the non-discriminating gravity and lamp measures. The behaviour depends on the specific wiring, not on the degree sequence, signs and contact strengths alone.
- **The rhythm lives in the MG.** The shuffles fixed the transducer and neuromuscular edges, so the rhythm must come from the specific motor-ganglion wiring (MGIN-MN coupling, crossed ACIN inhibition).

## 8. Limitations and open issues

**Data and wiring**

- **One specimen.** The connectome is one larva, with its own anomalies (three ACINs; the right anterior ACIN is missing).
- **No counts.** The matrices give cumulative contact depth, not synapse counts. Weights are linear in depth, an assumption.
- **Missing transmitters.**
  - 127 of 233 cells have no transmitter in Kourakis et al. 2019. Their 1221 chemical pairs (456 um, 33 % of the interneuronal contact depth) are excluded from the executable network.
  - 96 cells therefore have no signed chemical output, and 66 have no chemical or electrical path to a muscle.
  - The pr-AMG RN and AntRN signs are class majorities; individual cells may differ (5/8 and 8/10 VGAT).
- **Unverified mappings.** The BPN1/BPN2 to 90/92 and aaIN1-3 to 95/102/115 mappings are by order. 22 matrix cells appear in neither key.
- **Delays.** The legacy runner replaces axonal delays by a 1-tick hidden-to-hidden stage delay.

**Dynamics**

- **Declared, not measured.** Graded cells everywhere except Izhikevich chattering cells in the motor ganglion, plus tonic MGIN drive, glycine x6, gap conductance 0.005/um and the transducer gains. All are modelling choices from an open-loop sweep.
- **Tail beats only partly alternate.** In open loop the left and right muscle drives are mostly in phase (antiphase index -0.45) at ~12 Hz. Real larvae alternate, at ~10 Hz in tail flicks and ~33 Hz in swimming (Zega et al. 2006, cited by Ryan et al.). The contract preserves this network's own pattern, not the animal's.
- **No plasticity, neuromodulation or growth.** None of these is modelled; coronet cells (dopaminergic in the literature) act only through gap junctions.

**Body**

- **Scaling and fluid.** Reynolds-similar scaling and MuJoCo's ellipsoid fluid model are an engineering approximation, not CFD.
- **Fixed-ratio sinking.** Gravity is unscaled, so the sinking-to-swimming speed ratio is not that of the real larva.
- **Swimming is weak and mostly passive.**
  - Path speed is ~1 body length per second. The larva sinks head-down (trunk heavier); helical rolling does not emerge (roll < 0.1 Hz).
  - The four muscle columns stand in for 36 electrically coupled muscle cells, through one band command per side and a posterior conduction delay.
- **Ideal sensors.** Lamp, cone and otolith geometry are assumed; there is no water attenuation or occlusion. Coronet cells read depth, the pressure function once proposed for them. Touch trials stimulate the receptors directly (a virtual 30 ms probe) instead of a physical contact.
- **Not registered.** `ciona_tadpole` is not in `embodiment.py`'s generated registry (D-CT-004), so `run_sim.sh --robots ciona_tadpole=1` cannot select it yet. It loads, steps and runs NPC mechanics through the generic adapter tests (`adapters/mujoco/tests/native.rs`, now 30 bodies), and `ciona-sim` runs its closed loop.

**Method**

- **Explorer event order.** The explorer's capture writes a tick's spikes before its graded-equivalent events, so a network mixing spiking and graded hidden cells fails GNAT construction ("events must be sorted"). The converter orders spiking cells first as a workaround (D-CT-006); the fix belongs in `crates/aarnn-explorer/src/exec.rs`.
- **Separate runtime build.** `ciona-sim` links its own build of the runtime, because the MuJoCo adapter enables `serde_json/float_roundtrip`. Closed-loop results are compared only with closed-loop results.
- **Few seeds.** The open-loop contract uses 2 development and 4 locked-validation seeds, the closed loop 4 seeds per trial, to keep the search tractable on a shared host (~2.3 ms per runner step).
- **Weak closed-loop measures.** A paralysed network passes some closed-loop measures (section 7). Those measures are reported as non-discriminating rather than counted as preserved behaviour.

## 9. Reproduction

From the repository root (MuJoCo 3.17 at `$HOME/Developer/mujoco-3.17.0`; the raw workbooks copied from qc01 to `RAW`):

```bash
export AARNN_MUJOCO_DIR=$HOME/Developer/mujoco-3.17.0 LD_LIBRARY_PATH=$HOME/Developer/mujoco-3.17.0/lib
export RAYON_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 NM_SIM_PAR_MAX_WORKERS=1
cargo build --release -p aarnn-explorer
cargo build --release -p ciona-tadpole --bin ciona-connectome
cargo build --release -p ciona-tadpole --features sim --bin ciona-sim
OUT=target/ciona; N=$OUT/ciona_ryan2016.ciona-ryan2016-kourakis2019-v1.sparse.json
G=sim/content/embodiments/generated
# 1. convert (+ structural document and report), shuffled controls
target/release/ciona-connectome convert --raw RAW --assumptions configs/connectomes/ciona_ryan2016_v1.json --out $OUT
for s in 1 2 3; do target/release/ciona-connectome shuffle --input $N --seed $s --output $OUT/ciona_shuffled_s$s.sparse.json; done
# 2. body (pinned MuJoCo Python env) and the open-loop contract
target/robot-mujoco-venv/bin/python scripts/embodiment_ciona.py --network $N --check
target/release/ciona-sim suite --network $N --model $G/ciona_tadpole.xml --record $G/ciona_tadpole.json \
  --output examples/explorer/tasks/ciona_open_loop.toml
# 3. explorer: baseline, GNATs, reduction, locked validation, export
X=target/release/aarnn-explorer; P=target/ciona-explorer; C=configs/explorer/ciona.toml
$X project init --project $P --name ciona-tadpole
$X import --project $P --format sparse --input $N --name ciona
$X baseline --project $P --config $C --source ciona --split development --label ciona-dev
$X analyse --project $P --config $C --run ciona-dev
$X optimise --project $P --config $C --source ciona --select min-state-bytes --analysis ciona-dev-gnat
$X validate --project $P --config $C --candidate selected --split locked-validation
$X export --project $P --config $C --candidate selected --output target/ciona-bundle
$X verify-bundle --bundle target/ciona-bundle
$X derive --project $P --source ciona --name ciona-reduced --lower-like selected --write $OUT/ciona_reduced.network.json
# 4. controls: random reductions of the same size, shuffled connectome against the full contract
target/release/ciona-sim random-plan --network $N --k 68 --seeds 1,2,3,4,5 --output $OUT/randomA_k68.json
$X experiment --project $P --config $C --plan $OUT/randomA_k68.json
target/release/ciona-sim contract --reference $N --candidate $OUT/ciona_shuffled_s1.sparse.json \
  --suite examples/explorer/tasks/ciona_open_loop.toml --split development
# 5. closed loop: battery per network, scored against the full network
target/release/ciona-sim battery --network $N --model $G/ciona_tadpole.xml --record $G/ciona_tadpole.json --out $OUT/full.json
target/release/ciona-sim battery --network $OUT/ciona_reduced.network.json --model $G/ciona_tadpole.xml \
  --record $G/ciona_tadpole.json --out $OUT/reduced.json
target/release/ciona-sim score --reference $OUT/full.json --candidate $OUT/reduced.json
```

Check `free -g` and the load first, and wrap heavy runs in `systemd-run --user --scope -p MemoryMax=12G -p MemorySwapMax=0` (the laptop is shared); on Slurm nodes pass `--mem`.
