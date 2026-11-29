# C. elegans whole-connectome GNAT reduction

This page reports the first GNAT-guided reduction of a real, whole-animal synaptic connectome: the adult *C. elegans* hermaphrodite of Cook et al. (2019), 302 neurons, driving the MuJoCo worm body. Everything is simulated. Every reduced network is scored against the full simulated network, never against the animal. The living plan, with every decision and discarded run, is `docs/execplans/celegans-gnat.md`.

## Summary

| | Cells removed | Synapses removed | Open-loop contract, locked split | Closed-loop crawl |
|---|---|---|---|---|
| Explorer `optimise` (compact profile), validated candidate | **6 of 302 (2.0 %)**: AVAL, AVAR, AVDR, AVEL, DVA, PVCR | 644 of 5 892 (10.9 %) | **pass** | **fail** (forward-time fraction 0.52 against 0.80) |
| GNAT-ranked greedy accumulation | 105 (34.8 %) | 2 420 (41.1 %) | fail (1 criterion of `salt`) | fail: paralysed |
| Greedy prefix | 26 (8.6 %) | 670 (11.4 %) | narrow fail (2 criteria of `touch_anterior`, worst 1.19 x tolerance) | **pass** |
| Random, same size as the explorer candidate (6 cells) | 6 | 145-248 | 5 of 10 pass | 2 of 3 pass |
| Random, 26 cells | 26 | 720-993 | 1 of 10 pass | 0 of 2 pass |
| Degree-preserving shuffles | 0 (rewired) | 0 | 0 of 3 pass (29-31 % of criteria fail) | 0 of 2 pass; one shuffle still crawls realistically |

- **Against the designed fly (4 of 143).** The explorer removed 6 of 302 cells, about the same fraction. Both numbers are budget limits: every fly run, and the worm run, stopped at its proposal budget with almost every proposal passing.
- **No GNAT candidate passes both the open-loop contract and the closed-loop crawl.** The validated explorer candidate removes the reversal command interneurons AVA (both sides) and the stretch-receptor neuron DVA. It crawls, but spends three times longer going backward. A random 6-cell set (seed 3) passes both tests.
- **The open-loop muscle contract rejects shuffled wiring, but it does not protect behaviour.** In this model the AVA reversal command reaches no muscle within 1 s.
- **Biology.** The explorer's six cells are command interneurons, with high connectivity and with biological roles. They are not redundant left/right copies: three keep a partner, but the partners share only 30-46 % of their connections. What the model needs is the B-type forward circuit, the SMD/RMD head unit and the ASE-AIY/AIB-RIA chemosensory chain.

## 1. Dataset and network

**Dataset.** Cook, S. J. et al. (2019) *Whole-animal connectomes of both Caenorhabditis elegans sexes*, Nature 571, 63-71, doi:10.1038/s41586-019-1352-7. File: `herm_full_edgelist.csv` from OpenWorm c302 (`https://raw.githubusercontent.com/openworm/c302/master/c302/data/herm_full_edgelist.csv`, sha256 `142693f1...74c0ca`). **No licence is stated for the data: research use only.** The data, the generated connectome file and every network built from them are gitignored and never committed.

**The project's earlier worm network was not Cook 2019.** Its chemical synapses came from `celegans.py`, Busbice's 2014 GoPiGo connectome; only its gap junctions came from Cook 2019. The two chemical wirings share 2 076 of their neuron-to-neuron pairs (Jaccard 0.44: 1 050 pairs only in Busbice's, 1 562 only in Cook's). Its forward-crawling variant was also not a whole connectome: it was built with `--isolate bbc-minimal --isolate-add SMD,RMD`, which removes 290 neuromuscular, 320 chemical and 171 electrical pairs.

**This study's network: Cook 2019, whole.**

| Layer | Source | Size |
|---|---|---|
| Chemical, neuron to neuron | Cook 2019 | 3 638 pairs, 20 589 contacts, 34 autapses |
| Chemical, neuron to muscle | Cook 2019 (body-wall muscles to `MDL/MDR/MVL/MVR01-24`, vulval vm1/vm2 to `MVULVA`) | 928 pairs, 5 443 contacts, 96 channels |
| Electrical | Cook 2019 | 1 080 pairs |
| Excluded targets | pharyngeal muscles, marginal cells, hypodermis, intestine | counted in `cook2019_chemical.meta.json` |

- **Signs.** The neuromuscular synapses of the 26 GABAergic neurons (DD, VD, RME, AVL, DVB, RIS) are inhibitory; the importer's `--polarity transmitter` makes their neuron-to-neuron synapses inhibitory (268 inhibitory chemical pairs).
- **Weights** (`cook2019-total-matched-v1`). The summed neuron-to-neuron weight and the summed neuromuscular drive equal those of the calibrated earlier build; within each layer, relative weights are Cook's counts.
- **Cell models.** These are the project's forward-crawl recipe, recovered exactly from its build record: graded motor neurons and muscles, B-type stretch fields measured from each neuron's neuromuscular centroid, a head unit (SMD/RMD, head extent 0.45) and a DB tonic drive.
- **Study settings** (`celegans_gnat prepare`). AARNN depth 1, no morphology, no growth or plasticity, and no random "synaptic energy" kicks. The hidden layer is ordered with spiking cells first and graded cells last. Each setting has a reason, in section 6.

The network has 48 sensory channels, 302 hidden cells (186 spiking, 116 graded motor neurons), 96 graded muscles and 5 892 synapses.

## 2. Contracts

### Open loop: `celegans-open-loop-v1` (`examples/explorer/tasks/celegans_open_loop.toml`)

**Conditions.** Each of the seven 1 s conditions runs a fictive forward crawl: a head-to-tail bend wave (0.5 Hz, 0.65 L, amplitude 0.6) on the 24 proprioceptive channels, in the habitat's tonic background. At 300 ms one stimulus is added:

| Condition | Stimulus | Receptors driven |
|---|---|---|
| `crawl` | none | |
| `touch_anterior` | nose/head touch 0.8, 200 ms | ALM, AVM, ASH, FLP, OLQ, IL1 |
| `touch_posterior` | tail touch 0.8, 200 ms | PLM, PVD, PVM, PHC |
| `tap` | plate tap on the accelerometer, 20 ms | the touch receptor neurons |
| `odour_left`, `odour_right` | odour 0.6 on one side | AWA, AWC |
| `salt` | soluble attractant 0.5 at the nose | ASE, ADF, ASG, ASI |

**Criterion.** In each condition, the mean of every one of the 96 muscle outputs, over 300-600 ms and over 600-1000 ms (200-1000 ms for `crawl`), must stay within 10 % + 0.02 of the full network. That is 1 248 criteria, and every one must pass in every trial. This is the output-equivalence rule of the designed fly. Development seeds are 1 and 2; locked-validation seeds are 101-103. Each trial has a 4 ms onset jitter and a background spike probability of 0.002.

**Why muscles.** Muscles are the network's only outputs, so the explorer cannot score reversal itself, which is an AVA/AVD command state. Two further checks cover the behaviour: a neural probe (section 4.3) and the closed loop.

### Closed loop (`scripts/qa/celegans_gnat_closed_loop.sh`, `celegans_gnat gait`)

The closed-loop criteria were fixed before any candidate was run. Each run is 45 s, lock-step, in the habitat, with plate taps at 7.5, 22.5 and 37.5 s.

**The full network crawls forward.** Over 45 s it moves 1.75 L net (0.039 L/s), forward 80 % of the time, with a forward-wave fraction of 0.95, D/V muscle correlation -0.17, undulation at 1.2 Hz and curvature kL 1.65.

**Spread.** The closed loop is deterministic, so its spread is estimated by rerunning the full network with every weight scaled by 1 + 0.02 U(-1, 1) (two seeds).

**Pass criteria,** relative to the full network:

| Measure | Tolerance |
|---|---|
| speed | +-35 % |
| forward-time fraction | +-0.15 |
| forward-wave fraction | +-0.10 |
| D/V correlation | +-0.15 |
| undulation frequency | +-25 % |
| curvature | +-25 % |

**Taps are reported, not scored.** The full network reverses after 1 of 3 taps, while 58 % of 3 s windows away from the taps contain a spontaneous backward excursion. Taps therefore do not test touch-evoked reversal in this model.

## 3. Explorer run (compact profile `configs/explorer/celegans.toml`)

The explorer ran on qc05 (ARM64, 24 workers) from binaries built from this branch. Every step exited 0:

`import` → `baseline` → `analyse` → `optimise` → `validate` → `export` → `verify-bundle`

### Baseline and GNATs

The full network passes its own contract. GNAT analysis uses `effective-delivery-graded-v1` on the 14 development trials:

| Measure | Value |
|---|---|
| GNATs per trial | 8.5 |
| Mean causal depth | 3.5 |
| Max causal depth | 17 |
| Mean depth per participating neuron | 0.35 |
| Cells in no GNAT | 174 of 302 |
| Threshold calibration | `uncertain`; the default e^-5 threshold was kept |

Without stimulation, most interneurons are silent in the fictive crawl. Activity runs through the motor circuit:

- DVA has by far the most GNAT events (2 935);
- next come RMD, SMD and the B-type cells (170-270 each).

### Screen

- **Individually dispensable:** 262 of 302 cells pass the contract when removed alone.
- **Individually essential (40):** removing any one of these fails at least one task:
  - the forward motor circuit: DB3-7, VB1-10, DD4, DD5, SAA, SABD;
  - the head unit: SMD and RMD, all eight;
  - the chemosensory chain: ASEL, AIBL, AIYR, RIAL, RIAR, ASHR, AVER, AVBR;
  - IL1L, IL1VL and PDER.

### Beam search and candidate

The beam (width 1) adds one cell per round and evaluates every remaining hypothesis. It used its 1 500 proposals over rounds 2-7: 1 488 passed and 12 failed. The search **stopped at its budget, not at a functional limit**; the designed fly's runs also stopped at their budget with every proposal passing.

**Selected candidate `3514a8bb...`** removes AVAL, AVAR, AVDR, AVEL, DVA and PVCR:

| | Full network | Candidate | Change |
|---|---|---|---|
| Hidden cells | 302 | 296 | -6 (-2.0 %) |
| Synapses | 5 892 | 5 248 | -644 (-10.9 %) |
| State bytes (estimate) | 3 652 544 | 3 523 328 | -3.5 % |
| Step time (measured, qc05) | 1.89 ms | 1.72 ms | -9 % |

- **Validation.** Locked validation (seeds 101-103) passed. The exported bundle reproduces its validation in a clean process (`verify-bundle`: `validated`).
- **How the cells were chosen.** The beam keeps the cheapest passing child, and its cost key is (state bytes, synapses). State bytes depend only on the cell count, so the deciding term is the synapse count. The search therefore removes the most-connected dispensable cells first, in the order AVAL, AVAR, DVA, PVCR, AVDR, AVEL. The GNAT ranking only orders the hypotheses. Under this contract, 174 cells tie at zero GNAT events, and they are ordered alphabetically.

**Against the designed fly (4 of 143).** Both numbers are budget limits. The worm's 6 of 302 (2.0 %) is about the same fraction as the fly's 4 of 143 (2.8 %), with about the same number of rounds. Neither measures how redundant the network is. Section 3.1 measures that.

### 3.1 How far the contract allows (GNAT-ranked greedy accumulation)

The explorer's beam is budget-limited, so a second search measured how far the open-loop contract itself lets the network shrink. This search is an extension of the explorer, not an explorer command.

**Method** (`celegans_gnat greedy`). The 262 hypotheses are taken in the explorer's own rank order (fewest GNAT events first). Each cell stays removed when the cumulative, physically lowered network still passes every task on the development split. Batches of 24 prefixes are evaluated in parallel, and the first failing prefix rejects its last cell, so the decisions are exactly those of the sequential greedy. The run took 3 675 evaluations (6.6 h, Slurm on qc03).

| | Full | Greedy (development) | Greedy prefix 26 | Greedy prefix 52 |
|---|---|---|---|---|
| Hidden cells removed | 0 | **105** (-34.8 %) | 26 (-8.6 %) | 52 (-17.2 %) |
| Synapses | 5 892 | 3 472 (-41.1 %) | 5 222 (-11.4 %) | 4 904 (-16.8 %) |
| State bytes (estimate) | 3.65 MB | 1.72 MB (-52.8 %) | | |
| Open loop, locked split | pass | **fail** (`salt`: 1 criterion, worst distance 1.90) | fail, narrowly (`touch_anterior`: 2 of 576 criterion-trials, worst 1.19) | fail, narrowly (`touch_anterior`, worst 1.11) |
| Closed loop | reference | **paralysed** (muscle activation 0.01) | **pass** all six criteria (speed +19 %, forward 0.78, forward-wave fraction 0.96, D/V -0.15, 1.20 Hz, kL 1.53) | fail (forward time 0.59, -0.21) |

**Rejections.** The greedy rejected 157 of the 262 individually dispensable cells, so most cells that are dispensable alone are not dispensable together. AVAL, AVAR, DVA and PVCR, the beam's choices, were among the rejected. The greedy run reached them late, after other cells were gone, and by then each was needed.

**Why the 105-cell network passes open loop and is paralysed in the body.** The open-loop crawl imposes the proprioceptive wave, which stands in for the body. In the closed loop, the body must first bend for the stretch receptors to drive the B-type cells, and the 105-cell network never starts the cycle.

**The largest validated reduction found removes 26 cells.** Bracketed between the 26-cell prefix (passes) and the 52-cell prefix (fails), that prefix crawls within every closed-loop criterion. It is not an optimum. Because 174 cells tie at zero GNAT events, the first 26 of the rank order are alphabetical:

- ADA, AIM, AIN, ALN, CAN: whole left/right pairs;
- nine of the eleven AS motor neurons;
- ALA and AVG;
- ADER, AVFL, AVHL, BAGL: one side each;
- DD6.

**Random control at N = 26 (control a).**

- **Open loop:** 1 of 10 random 26-cell sets passes the open-loop contract on the locked split. The other nine fail 1-7 tasks, with up to 18 % of criteria over tolerance.
- **Closed loop:** both sets run fail. Seed 1 crawls, but backward-biased and stiff (forward time 0.46, D/V +0.16, kL 1.12); seed 2 is paralysed.

**At equal size, the GNAT-ranked order beats random removal by a wide margin:** its prefix nearly passes open loop and passes closed loop. At 105 cells, all 10 random sets fail every task (29-57 % of criteria over tolerance), and the one run in the closed loop is paralysed.

## 4. Validation in the closed loop and in the neural probe

### 4.1 Closed loop (45 s, criteria in section 2)

| Network | Speed L/s | Forward time | Backward time | Forward-wave fraction | D/V corr. | Undulation Hz | kL | Verdict |
|---|---|---|---|---|---|---|---|---|
| full network | 0.039 | 0.80 | 0.10 | 0.95 | -0.17 | 1.20 | 1.65 | reference |
| weights +-2 %, seed 1 | 0.046 (+17 %) | 0.77 | 0.13 | 0.97 | -0.18 | 1.18 | 1.68 | pass |
| weights +-2 %, seed 2 | 0.039 (-1 %) | 0.85 | 0.11 | 0.96 | -0.18 | 1.18 | 1.68 | pass |
| **explorer candidate (-6)** | 0.047 (+21 %) | **0.52** | 0.32 | 0.98 | -0.24 | 1.16 | 1.81 | **fail** (forward time -0.28) |
| greedy prefix 26 | 0.046 (+19 %) | 0.78 | 0.11 | 0.96 | -0.15 | 1.20 | 1.53 | **pass** |
| greedy prefix 52 | 0.047 (+21 %) | 0.59 | 0.33 | 0.97 | -0.19 | 1.16 | 1.79 | fail (forward time -0.21) |
| greedy, 105 cells | 0.001 | 0 | 0 | 0.50 | +0.01 | 0.87 | 0.05 | fail: paralysed |
| random 6, seed 1 | 0.047 (+21 %) | 0.67 | 0.24 | 0.98 | -0.11 | 1.36 | 1.70 | pass |
| random 6, seed 2 | 0.047 (+21 %) | 0.55 | 0.34 | 0.97 | -0.24 | 1.16 | 1.78 | fail (forward time -0.25) |
| random 6, seed 3 | 0.039 (0 %) | 0.69 | 0.21 | 0.95 | -0.15 | 1.22 | 1.65 | pass |
| random 26, seed 1 | 0.042 (+8 %) | 0.46 | 0.15 | 0.89 | +0.16 | 1.29 | 1.12 | fail (forward time, D/V, kL) |
| random 26, seed 2 | 0.001 | 0 | 0 | 0.48 | +0.10 | 0.73 | 0.05 | fail: paralysed |
| random 105, seed 1 | 0.001 | 0 | 0 | 0.48 | 0.00 | 0.58 | 0.07 | fail: paralysed |
| shuffle, seed 1 | 0.001 | 0 | 0 | 0.50 | -0.01 | 0.69 | 0.06 | fail: paralysed |
| shuffle, seed 2 | 0.035 (-9 %) | 0.58 | 0.35 | 0.87 | -0.33 | 1.27 | 2.00 | fail (forward time, D/V) |

**The explorer's candidate does not preserve the crawl.**

- **It still crawls.** It moves at a similar speed, with forward waves, normal frequency and normal curvature.
- **It spends far more time going backward:** 32 % against 10 %.
- **It reverses after every tap** (3 of 3, Δv -0.14 L/s after the first), against 1 of 3 for the full network.

The open-loop contract therefore passed a network whose behaviour changed.

### 4.2 Open-loop controls (locked split, `celegans_gnat evaluate`)

The contract distance of a criterion is |candidate - full| divided by the criterion's tolerance, so a criterion passes at 1 or below.

| Network | Tasks passed | Criteria over tolerance | Median distance | Worst distance |
|---|---|---|---|---|
| explorer candidate (-6) | 7 / 7 | 0 | | |
| weights +-2 %, 3 seeds | 7 / 7 each | 0 | 0.006-0.008 | 0.31-0.50 |
| degree-preserving shuffles, 3 seeds | 0 / 7 each | 29-31 % | 0.28-0.43 | 6.1-16.1 |
| random 6 cells, 10 seeds | 5 of 10 pass all tasks | 0-13 % | 0.004-0.066 | 0.37-8.0 |
| greedy, 105 cells | 6 / 7 (`salt` fails) | 0.03 % | 0.084 | 1.90 |
| greedy prefix 26 / 52 | 6 / 7 (`touch_anterior` fails) | 0.05 % | 0.017 | 1.19 / 1.11 |
| random 26 cells, 10 seeds | 1 of 10 pass all tasks | 0-18 % | 0.02-0.09 | 0.95-8.2 |
| random 105 cells, 10 seeds | 0 of 10 | 29-57 % | 0.24-1.54 | 8.2-8.3 |

### 4.3 Neural probe (`celegans_gnat probe`, seed 1)

The probe compares each condition with `crawl`, so the change from stimulation is read at the neuron level. Changes are in the 300-600 ms window, in Hz per cell.

| Condition | Full network | Explorer candidate |
|---|---|---|
| anterior touch | ALM +8, AVM +10, **AVA +13**, AVD +7, AVB +8, **PVC +7**; DA/VA stay silent; largest muscle change 0.74 (head, at onset) | ALM +7, AVM +7, AVA removed, AVD +7, AVB +5, **PVC 0**; muscle change 0.74 |
| posterior touch | PLM +12, PVD +7, PVC +3 | PLM +10, PVD +7, PVC +3 |
| salt | ASE +10, RIA +15, AIY +8, AVB +5 | ASE +10, RIA +15, AIY +7, AVB +3 |
| odour left | AWC +5, RIA +7, AIY +3 | unchanged |

**Anterior touch does recruit the reversal command,** AVA and AVD, in the full network. But that command reaches no muscle within 1 s, because the A-type motor neurons stay silent. The large, fast head-muscle response to touch bypasses AVA.

**This is why the muscle contract cannot see the reversal pathway.** A candidate without AVA keeps every muscle response, yet in the closed loop it changes the balance between forward and backward crawling.

## 5. Controls

### (a) Random removal of the same number of cells

**Open loop.** Ten random 6-cell sets, drawn uniformly from all 302 cells:

- **5 of 10 pass** the open-loop contract on the locked split (Clopper-Pearson 95 % interval 0.19-0.81).
- **The failing sets** each contain an individually essential cell (SAADR or SMDDL, VB5, AIBL or VB1, DB4), except seed 10, which fails only `salt`.
- **Expected pass rate.** About 43 % would be expected, because 40 of 302 cells are essential: (262/302)^6.
- **Synapses.** The random sets remove 145-248 synapses; the explorer's candidate removes 644.

**Closed loop.**

| Random set | Result | Change in forward time |
|---|---|---|
| seed 1 | passes the closed-loop criteria, although it failed the open-loop contract | -0.13 |
| seed 2 | fails | -0.25 |
| seed 3 | passes the closed-loop criteria **and** the open-loop contract: AIBR, DD6, IL1DL, M5, PHCL, VC1 | -0.11 |

The two contracts disagree in both directions. The explorer candidate passes open loop and fails closed loop; random seed 1 does the reverse. **The open-loop muscle contract is not a reliable proxy for the crawl.**

### (b) Degree-preserving shuffled connectome

**Construction** (`celegans_gnat shuffle`):

- **Chemical synapses:** directed double-edge swaps of the neuron-to-neuron synapses, 10 accepted swaps per edge. Each cell keeps its in- and out-degree and its own output weights, so Dale's sign rule holds, and the 34 autapses stay in place.
- **Gap junctions:** undirected swaps, with each cell's degree and each junction's conductance kept.
- **Unchanged:** the sensory and neuromuscular projections.
- **How far it moves the wiring:** 9-11 % of chemical edges, and 7-8 % of gap junctions, end where they started.

**Open loop.** All three shuffles fail every one of the 7 tasks, with 29-31 % of criteria over tolerance. **The contract separates the real wiring from shuffled wiring clearly,** and it tolerates ±2 % weight noise.

**Closed loop.**

| Shuffle | Result |
|---|---|
| seed 1 | paralysed: muscle activation 0, no movement |
| seed 2 | crawls forward realistically: 0.035 L/s (-9 %), forward-wave fraction 0.87, curvature 2.0, undulation 1.27 Hz; fails 2 of the 6 criteria (forward time 0.58, D/V correlation -0.33) |

Seed 2 is the point of the 2026 preprint. **A shuffled connectome can produce a realistic crawl,** so "it crawls" alone would not have distinguished it from the real wiring. Here the open-loop contract and the gait details still distinguish it.

### (c) Natural variation between animals (Witvliet et al. 2021)

**Not run.** It was optional, and the time went to the confounds in section 6. The procedure for a later run:

1. Take the eight developmental connectomes from NemaNode or WormWiring (no licence stated, so research use only).
2. Map them onto the same 302 names.
3. Measure, for the cells GNAT removes and for random cells, how variable their connections are between animals.

## 6. Confounds found and fixed on the way

Each of these would have biased the result, and each is recorded in the ExecPlan.

1. **Morphology regrown on lowering** (D-001). `lesion::lower` drops `runtime_state`, which holds the frozen morphology. A lowered morphology network would therefore regrow its routes, attenuation and morphology-indexed release draws. The study runs without morphology.
2. **Random kicks dealt in index order** (D-009). The importer's `aarnn_synaptic_energy_randomness = 0.001` gives every cell a 10 mV/ms kick at about 1 Hz, drawn in dense-index order. Removing any cell re-deals every later cell's kicks.
   - With the kicks on, the same network in two cell orders differed by 0.76 in muscle output within 50 ms, and failed all 7 tasks against itself.
   - With the kicks off, the two orders agree to 9e-10 over 1 s.
3. **Unsorted events** (D-008). The explorer refuses GNAT analysis when spiking and graded cells interleave in the hidden layer (`events must be sorted by (tick, micro, neuron, id)`). The recorder pushes a step's spikes before its graded events, and the worm mixes the two. The study orders spiking cells first; this changes only floating-point summation order. **The explorer defect should be fixed by its owners.**
4. **Depth 0 is paralysed** (D-005). The whole connectome co-contracts at depth 0 (D/V +0.80), so the study uses depth 1.

## 7. Biological reading

### The explorer candidate's six cells

| Cell | Class | Left/right partner | Partner kept | Partner wiring overlap (Jaccard) |
|---|---|---|---|---|
| AVAL, AVAR | AVA, backward command | each other | no: the whole class is removed | 0.46 |
| AVDR | AVD, backward command | AVDL | yes | 0.41 |
| AVEL | AVE, backward command | AVER | yes | 0.30 |
| PVCR | PVC, forward command and posterior touch | PVCL | yes | 0.40 |
| DVA | DVA, proprioceptive and stretch interneuron, unpaired | none | n/a | n/a |

All six are cholinergic interneurons (`Interneuron:acetylcholine`): 5 of that type's 19 classes are touched, and 2 classes, AVA and DVA, are removed entirely.

**Partial redundancy.** Three of the five paired cells keep their partner (AVD, AVE and PVC). But the partners share only 30-46 % of their partner sets, so a remaining cell is not a copy of the one removed.

**Not redundant in biology.**

- AVA is the main driver of backward locomotion. Ablating both AVAs abolishes or strongly reduces reversals (Chalfie et al. 1985; Piggott et al. 2011).
- DVA is the proprioceptive neuron that modulates the bending wave (Li et al. 2006).

The contract allowed their removal because **the simulated A-type backward circuit is silent in every open-loop condition.** The cells are dispensable to this model's muscle outputs, not to the worm. The closed loop shows the cost: the balance between forward and backward crawling shifts.

**What is essential in the model** is biologically coherent:

- the B-type forward motor circuit;
- the SMD/RMD head unit;
- the cross-inhibitory DD cells;
- the ASE-AIY/AIB-RIA chemosensory chain.

Several essential cells are one-sided (ASEL, AIBL, AIYR, RIAL), which recalls the known left/right asymmetry of ASE.

### The greedy accumulation's 105 cells

The 105 cells span every modality:

| Modality | Removed | Present in the network |
|---|---|---|
| Sensory | 33 | 68 |
| Interneuron | 27 | 82 |
| Motor | 25 | 118 |
| Pharyngeal | 16 | 18 |
| Neuromodulatory | 4 | 16 |

- **Whole classes:** 39 classes are removed entirely, for example the pharyngeal I2-I6, M1-M5 and MC, NSM, RID, RIS, URX, AQR, PQR, ASJ, ADL, ADF, FLP and the posterior touch cells PLM, PVD and PVM.
- **Pairs:** of the 71 cells with a left/right partner, only 23 keep theirs, and those partners share a median 13 % of their partner sets.
- **One side of a pair:** ASER goes while ASEL stays; ASEL is individually essential for `salt`, which mirrors the real ASE asymmetry.

**What survives.** The pharynx barely connects to the somatic nervous system (only through RIP), so its loss is expected to be invisible here. The removal of the posterior touch receptors, of AVD and of most head sensory neurons shows the contract's limit again: their responses change muscle means by less than the tolerance. **This is not evidence that the animal could do without them**, and the network is paralysed in the closed loop.

## 8. Limitations

- **Simulated only.** Contracts compare reduced networks with the full simulated network, never with worms. The model's cell dynamics are surrogates (Izhikevich spiking interneurons, graded motor neurons and muscles) with study-level settings (depth 1, no morphology, no plasticity, no noise kicks).
- **Weak open-loop contract.** Muscles are the only outputs, and the motor output in the fictive crawl is dominated by proprioceptive drive. As a result, the 10 % + 0.02 rule:
  - sees stimulus pathways only weakly (anterior touch differs from posterior touch in 5 of 192 measures);
  - cannot see the AVA reversal command.

  It rejects shuffled wiring, but it is not a reliable proxy for the closed-loop crawl.
- **Deterministic closed loop.** Its spread comes from two ±2 % weight perturbations, not from an animal or noise distribution. One run per network.
- **Taps do not test reversal.** They do not evoke reversal above the full network's spontaneous rate, so touch-evoked reversal is reported but not scored. No direct nose touch is applied in the closed loop.
- **Budget-limited search.** The explorer's beam is limited by its budget for any network with many dispensable cells, and its choice is driven by synapse count rather than GNAT rank.
- **Dataset.** The data licence is unstated (research use only). The mapping of Cook's vulval muscles onto one `MVULVA` channel and the exclusion of pharyngeal muscles are study assumptions.

## 9. Reproduction

Build:

```bash
cargo build --locked --release -p aarnn-explorer --example celegans_gnat --bin aarnn-explorer
cargo build --locked --release --no-default-features --features engine_runtime,ui,robot_io --bin aarnn_rust --bin tcp_aer_ipc_bridge
AARNN_MUJOCO_DIR=$HOME/Developer/mujoco-3.17.0 cargo build --locked --release -p aarnn-mujoco --features native
```

Network (dataset files gitignored):

```bash
X=target/release/examples/celegans_gnat
$X cook-connectome --edgelist data/celegans/herm_full_edgelist.csv --neurons-from celegans.py \
  --out target/celegans-gnat/cook/cook2019_chemical.py --meta target/celegans-gnat/cook/cook2019_chemical.meta.json
python3 scripts/build_celegans_network_json.py --connectome target/celegans-gnat/cook/cook2019_chemical.py \
  --output target/celegans-gnat/build/cook2019_full.json --config-out target/celegans-gnat/build/cook2019_full.config.json \
  --weight-per-synapse 0.0109493 --nmj-gain 29.359 --motor-model graded --muscle-model graded --synaptic-gain 14 \
  --proprio-gain 0.25 --b-proprioception stretch --b-field 0.35 --b-field-origin muscle --head-proprio-gain 0.15 \
  --head-proprioception stretch --head-extent 0.45 --rmd-proprio-gain 0.15 --graded-release-hz 20 --muscle-tau 20 \
  --tonic DB=1.5 --tonic VB=0
$X prepare --input target/celegans-gnat/build/cook2019_full.json --out target/celegans-gnat/study/cook_d1.json \
  --config-out target/celegans-gnat/study/cook_d1.config.json --depth 1 --label "cook2019 whole connectome"
```

The importer needs the gitignored template `network.json` (sha256 `516166e1...`). The study network's sha256 is `a5e5c401...`.

Contract, explorer pipeline and controls:

```bash
$X suite --network target/celegans-gnat/study/cook_d1.json --background <gait.json of the 30 s exploratory run> \
  --out examples/explorer/tasks/celegans_open_loop.toml
E=target/release/aarnn-explorer; P=target/celegans-explorer; CFG=configs/explorer/celegans.toml
$E import --project $P --format aarnn-snapshot --input target/celegans-gnat/study/cook_d1.json --name celegans-cook2019
$E baseline --project $P --config $CFG --source celegans-cook2019 --split development --label intact-development
$E analyse --project $P --config $CFG --run intact-development
$E optimise --project $P --config $CFG --source celegans-cook2019 --select min-state-bytes --analysis intact-development-gnat
$E validate --project $P --config $CFG --candidate selected --split locked-validation
$E export --project $P --config $CFG --candidate selected --output bundle && $E verify-bundle --bundle bundle
$X shuffle --network <study> --seed 1 --out shuffle_s1.json --config-out shuffle_s1.config.json
$X perturb --network <study> --sigma 0.02 --seed 1 --out perturb_s1.json --config-out perturb_s1.config.json
$X random --network <study> --n 6 --seeds 1,2,3,4,5,6,7,8,9,10 --source celegans-cook2019 --plan-out random6_plan.json
$X evaluate --reference <study> --suite examples/explorer/tasks/celegans_open_loop.toml --split locked-validation \
  --reference-cache ref.json --plan random6_plan.json --network shuffle_s1.json --threads 10 --out eval.json
$X hypotheses --project $P --analysis <analysis object> --out hypotheses.json
$X greedy --reference <study> --suite examples/explorer/tasks/celegans_open_loop.toml --split development \
  --reference-cache ref_dev.json --hypotheses hypotheses.json --threads 24 --out greedy_dev.json
$X probe --network <network> --suite examples/explorer/tasks/celegans_open_loop.toml --seed 1 --threads 7 --out probe.json
$X classes --network <study> --remove <IDs or candidate>
scripts/qa/celegans_gnat_closed_loop.sh <network> <config> <out dir> 45
```

Set `NM_DISABLE_OPENCL=1 RAYON_NUM_THREADS=1 NM_SIM_PAR_MAX_WORKERS=1` for `celegans_gnat` evaluations, as the explorer's workers do. Cap memory with `systemd-run --user --scope -p MemoryMax=...` or Slurm `--mem`.

Artefacts are archived on `qc01:/home/srv-archive/connectomes/celegans-gnat/`: the networks, the explorer records (logs, optimisation report, GNAT analysis, exported bundle), the evaluation, greedy and probe records and the closed-loop traces. The full explorer project stayed on qc05.

