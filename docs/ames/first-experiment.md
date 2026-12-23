# AMES first experiment (spec section 8)

> **Hardware status: SIMULATED.** No FPAA was programmed or measured. Every AN231E04 number below comes from the AMES resource model and switched-capacitor simulator. Its device figures are cited in [gap-assessment.md](gap-assessment.md), and those not documented by the vendor are marked ASSUMED there. The only measured quantity is the CPU time of the digital AARNN variant on the development laptop.

## Question

How many biologically faithful AARNN compartments, neurons or microcircuits can one AN231E04 represent, at what energy and timing accuracy? And which mix of analogue circuit, digital logic and software reaches the required fidelity most cheaply?

## Structure under test

The built-in canonical neuron, `ames reference` (`biological_reference::canonical`):

- **Soma:** engine Izhikevich RS preset (a 0.02, b 0.2, c -65 mV, d 8), with AARNN adaptive threshold (tau 200 ms, increment 0.5) and 2 ms refractoriness. Source: the engine's `apply_aarnn_human_biomimicry_defaults` preset.
- **Dendrites:** 2 basal and 2 apical branches with 3 compartments each, 12 in total.
  - Compartment length is the network's trunk scale (basal 0.75, apical 1.35).
  - Membrane tau is 20 ms, a literature default.
  - Axial coupling comes from `aarnn_distance_attenuation_per_unit` 0.15.
  - Forward and back-propagation gains are the preset values (basal 1.10 / 0.95, apical 0.85 / 1.25).
- **Synapses:**
  - 24 excitatory synapses, 2 per compartment, weight 24.
  - 6 inhibitory synapses, one per trunk plus two perisomatic, weight 14.
  - Kinetics: AMPA 5 ms, NMDA 100 ms (ratio 0.25, voltage gate slope 0.04 at the local compartment), GABA 10 ms.
  - Each synapse is scaled by its driving force, using AARNN reversal potentials (0 and -80 mV).
  - Delays are 0.6-3.5 ms, from the engine transport model with procedural axon lengths.
- **Active dendrites:** the AARNN calcium/plateau kernel (calcium tau 120 ms, plateau tau 350 ms) on every compartment.

The dendritic layout, the synapse placement and the weights are procedural. The provenance map in the reference records this; no measured morphology is used.

Extraction from real AARNN networks also works, for example `ames reference --network network_celegans.json --neuron AVAL`:

- 83 afferents (82 excitatory) with weights from `w_in`/`w_hh_rec`;
- delays from topo positions through the engine transport model;
- bio parameters from the `Interneuron:acetylcholine` type.

The designed robot circuits (hexapod reflex, zebrafish swim, NAO) use graded (non-spiking) cells. Phase 1 rejects those with a typed NotYetSupported error.

## Implementations

All four variants receive the same stimuli. The ground truth is the reference model integrated at 0.05 ms.

| Variant | What it is |
|---|---|
| (a) | The fully digital AARNN neuron at the engine's production step (1 ms, 0.5 ms Izhikevich sub-steps, arrivals on the 1 ms grid). |
| (b) | An all-analogue FPAA membrane plus dendritic circuit, running in real time. Every compartment, receptor trace, NMDA gate (LUT), driving force (multiplier), active-dendrite stage, the Izhikevich soma (multiplier squarer), recovery and threshold adaptation are analogue CAMs. Events are pulses from the host. Op-amp auto-null is on. |
| (c) | A hybrid FPAA/FPGA design. Analogue compartments and soma. Synaptic traces, NMDA gating, driving force, active dendrite and threshold adaptation run on an FPGA (24-bit state, 20 us update) through 12-bit converters. Events are scheduled by the FPGA. |
| (d-bio) | A reduced circuit found by the optimisation engine under the **biological-fidelity** constraint and a 4-chip budget (one Pi.Ka board). |
| (d-func) | A reduced circuit found under the **functional-equivalence** constraint and the same budget. |

Both searches are seeded with:

- (b) and (c);
- a hand-written reduced start point;
- the GNAT candidates, each applied to (b) and to (c).

They optimise five objectives on the training split only, and use a different simulated device instance (mismatch seed) from the one used for the held-out verdicts.

## Stimuli

Train and held-out stimuli come from disjoint seed namespaces and differ in kind. The optimiser never sees the held-out split.

| Protocol | Train | Held-out |
|---|---|---|
| Synaptic drive (2 s) | Poisson, rates (8, 12), (14, 20) and (5, 8) Hz for E and I | Rate-modulated at 4 Hz with depth 0.8; correlated (c = 0.25); Poisson (11, 16) Hz |
| Somatic current steps (600 ms) | 5, 8, 14, 22 | 6.5, 11, 18, 26 |
| Dendritic integration (k inputs on the distal compartment, synchronous and asynchronous) | First basal branch, k = 1, 2, 4, 6 | First apical branch, k = 1, 2, 4, 6 |
| Perturbation (1 ms pulse during tonic firing) | Tonic 9, phases 0.2, 0.5, 0.8 | Tonic 12, phases 0.35, 0.65, 0.9 |

## Acceptance thresholds (held-out)

| Verdict | Requirement |
|---|---|
| Biological fidelity | Every condition below holds |
| | Minimum coincidence factor Gamma >= 0.80 (+-2 ms) |
| | van Rossum distance squared per reference spike <= 0.30 (tau 10 ms) |
| | Spike-count error <= 10 % |
| | Soma RMSE <= 2 mV, with spikes excised |
| | Dendrite RMSE <= 2 mV |
| | Adaptation-index error <= 0.05 |
| | F-I error <= 10 % |
| | Dendritic-integration error <= 15 % |
| | Perturbation-response error <= 0.10 |
| Functional equivalence | Minimum Gamma >= 0.60 and spike-count error <= 20 % on synaptic drive only. This says nothing about membranes, dendrites or adaptation. |

## Run

Command:

```bash
systemd-run --user --scope -p MemoryMax=12G \
  ames experiment first --budget full --seed 1 --threads 15 --max-chips 4 \
  --out <dir> --registry <dir>
```

Run parameters:

- Searches: three, each with population 32 and 24 generations:
  - biological constraint, 4 chips;
  - functional constraint, 4 chips;
  - biological constraint, 64 chips.
- Robustness: 5 simulated device instances.
- Ground truth: the 0.05 ms reference.
- Host: a 16-core laptop. Elapsed time: 35 minutes for the searches and variants.

The run writes `report.json` (every metric, genome, archive and resource estimate) and `summary.md` (the tables below). Every circuit variant is registered as a phenotype with its verdicts.

A second invocation of the same command, with the final binary:

- resumed all three searches from their checkpoints, so none re-ran;
- regenerated the report in 206 s;
- reproduced every held-out metric exactly. Only the measured CPU time of (a) changed.

The registry recorded the second run's phenotypes as version 2, because their provenance (binary path, commit) differs.

## Results (held-out stimuli; hardware SIMULATED)

### Update, 9 December 2026: I/O-aware partition

The tables after this section are the original run (datasheet device, greedy partitioner). The experiment was re-run on both device profiles with three changes:

- **An I/O-aware partition** (`resource_estimator::partition`). First-fit as before. Then, while a chip's I/O cells overflow, it moves single blocks or whole groups off that chip, to another chip or a new one. Each move is ranked by I/O overflow, then by chips used, then by total I/O. When no single move helps, it tries swaps. It runs only when first-fit overflows.
- **FPGA pre-sum** (`GeneratorOptions::fpga_presum`, on by default). All digital inputs of one analogue block are summed in the FPGA and cross on one DAC channel instead of one each. Fidelity-neutral (24 paired seeds, sign test p = 0.84).
- **A time-multiplexed FPGA model** (`FpgaArchitecture::TimeMultiplexed`, the default). One small FPGA (ASSUMED iCE40 UP5K: 48 MHz, 4 MAC lanes, 2000 datapath LUTs, 1 Mbit RAM) steps every digital block in turn. Its load is the largest of MAC throughput, LUTs and state bits. The old model gave each block 200 dedicated LUTs and is still reported (`fpga_fraction_dedicated`).

Command: `ames experiment first --budget full --seed 1 --threads 8 --max-chips 4 --device pika-measured|datasheet` (both run at the same time on the 16-core laptop: 6888 s and 5864 s).

| Variant (held-out) | Measured device: chips, fits? | Measured: Gamma mean / min | Measured: biological failures | Datasheet device: chips, fits? | Datasheet: Gamma mean / min |
|---|---|---|---|---|---|
| (b) all analogue | 38, **yes** | 0.79 / 0.76 | coincidence 1.22x, adaptation 1.30x | 38, no: the plateau stages need a clock below the 1 kHz floor | 0.77 / 0.72 |
| (c) hybrid | 6 + 0.38 FPGA, **yes** | 0.83 / 0.76 | coincidence 1.19x, adaptation 1.40x, dendritic integration 1.60x, perturbation 3.80x | 6 + 0.38 FPGA, **yes** | 0.83 / 0.76 |
| (d-bio) 4-chip budget | 4, yes | 0.49 / 0.47 | 5 metrics, up to 4.60x | 4, yes | 0.51 / 0.44 |
| (d-func) 4-chip budget | 4, yes | 0.49 / 0.42 | 4 metrics, up to 4.36x | 4, yes | 0.50 / 0.42 |
| (d-bio-64) 64-chip budget | 13 + 0.38 FPGA, yes | **0.84 / 0.77** | coincidence 1.14x, adaptation 1.34x, dendritic integration 1.18x, perturbation 1.10x | 6 + 0.38 FPGA, yes | 0.77 / 0.67 |

What changed:

- **The full 12-compartment structures fit their chips.** The hybrid (c) fits on 6 chips. Before, it was 4 chips with 17 I/O cells used out of 7 on two of them. The all-analogue (b) fits on 38 chips on the measured device. On the datasheet device, (b) is held back by its clock floor, not by I/O.
- **The FPGA assumption decides whether (c) fits.** Under the time-multiplexed model one assumed-size FPGA runs at 38 % load. Under the dedicated model (c) needs 7.7 of them, and the estimator reports a violation.
- **The first verified functional capacity.** On the measured device, (c) passes functional equivalence on held-out stimuli and fits the hardware: 6 chips per neuron, or **0.167 neurons per AN231E04**. That is 1.09 J per biological second, 1.03 W in real time, a 0.73 ms spike-time error and Gamma 0.83. It is not robust: 4 of 5 simulated device instances pass, and the worst minimum Gamma is 0.58 (the functional verdict needs 0.60). On the datasheet device the cheapest such design is (d-bio-64), also 6 chips.
- **The 64-chip biological search now finds feasible circuits that pass on the training split.** It reached train bio mismatch 0.72 on the measured device and 0.98 on the datasheet device. None generalises. On held-out stimuli the measured-device circuit fails by at most 1.34x, the closest any feasible circuit has come. The datasheet circuit fails by 3.76x.
- **Biologically faithful capacity is still zero.**

### Verdicts and metrics (original run, 5 December, datasheet device)

| Variant | Biological fidelity | Functional equivalence | Gamma mean / min | vR^2 per spike | Rate error | Soma RMSE mV | Dendrite RMSE mV | Adaptation error | F-I error | Dendritic-integration error | PRC error | Spike MAE ms |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| (a) digital AARNN, engine step 1 ms | fail | fail | 0.20 / 0.16 | 0.54 | 0.15 | 3.42 | 6.19 | 0.042 | 0.14 | 0.04 | 0.32 | 1.03 |
| (b) all-analogue FPAA, real time | fail | **PASS** | 0.77 / 0.72 | 0.21 | 0.12 | 0.93 | 0.69 | 0.063 | 0.05 | 0.08 | 0.10 | 0.60 |
| (c) hybrid FPAA/FPGA | fail | **PASS** | 0.80 / 0.76 | 0.13 | 0.01 | 0.67 | 0.87 | 0.075 | 0.06 | 0.10 | 0.12 | 0.69 |
| (d-bio) optimised, biological constraint, 4 chips | fail | fail | 0.33 / 0.23 | 0.36 | 0.23 | 1.77 | 6.74 | 0.015 | 0.21 | 1.05 | 0.36 | 0.97 |
| (d-func) optimised, functional constraint, 4 chips | fail | fail | 0.11 / 0.08 | 1.26 | 0.47 | 2.98 | 10.33 | 0.675 | 0.56 | 0.99 | 1.00 | 0.78 |
| (d-bio-64) optimised, biological constraint, 64 chips | fail | fail | 0.28 / 0.16 | 0.39 | 0.16 | 1.70 | 6.61 | 0.015 | 0.20 | 0.89 | 0.46 | 1.09 |

Where (b) and (c) failed the biological verdict:

- **(b):** Gamma at 1.38x tolerance, spike count at 1.21x, adaptation index at 1.26x.
- **(c):** Gamma at 1.19x, adaptation index at 1.49x, perturbation response at 1.19x.

Both are functionally equivalent on the main device instance, but not robustly so. Across five simulated device instances (different capacitor mismatch, offsets and noise), (b) stayed functionally equivalent on 3 of 5 and (c) on 4 of 5. The worst minimum Gamma was 0.56 for (b) and 0.53 for (c), below the 0.60 the functional verdict requires. No instance passed the biological verdict.

### Structure, hardware and energy (SIMULATED)

The ideal-structure column is the same genome as an ideal continuous-time circuit, which isolates the structural error.

| Variant | Ideal-structure bio | Chips | Op-amps | Comparators | Capacitors | Analogue I/O | FPGA blocks | Time scale | Energy J per bio-s | Real-time FPAA W | US$ | Fits the hardware? |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| (a) | - | - | - | - | - | - | - | - | 0.015-0.017 (measured CPU time x ASSUMED 10 W) | - | - | n/a |
| (b) | 0.46 | 28 | 218 | 43 | 624 | 244 | 0 | 1 | 6.7 | 6.7 | 1092 | **no**: I/O cells exceeded on most chips |
| (c) | 0.46 | 4 | 17 | 2 | 95 | 49 | 190 | 1 | 0.94 | 0.89 | 166 | **no**: I/O cells 17/7 on two chips; about 7 assumed-size FPGAs |
| (d-bio) | 4.73 | 3 | 20 | 4 | 66 | 10 | 27 | 0.76 | 0.46 | 0.56 | 127 | no, by 2 %: 1.02 assumed-size FPGAs |
| (d-func) | 13.5 | 3 | 19 | 3 | 61 | 10 | 6 | 0.011 (90x faster) | 0.0066 | 0.54 | 127 | **yes** |
| (d-bio-64) | 4.99 | 3 | 20 | 4 | 66 | 10 | 27 | 0.72 | 0.44 | 0.56 | 127 | no, by 2 %: 1.02 assumed-size FPGAs |

Timing resolution:

- The comparator clock is 0.13 us of biological time at real time.
- Event scheduling is 10 us on the host or 10 ns on the FPGA. In the 90x accelerated (d-func) these become 11 us and 0.9 ms of biological time.
- The slowest analogue clocks run at 0.5-3 ms of biological time. They carry the 100-350 ms dynamics.

### What the searches found

Each search ran 24 generations of 32 genomes (723-747 evaluations).

**No search found a point that fits the hardware and meets its acceptance constraint on the training split.** Constrained domination therefore drove all three towards the least hardware violation, and they converged on the same structure: one compartment per branch, same-class branches shared, digital synaptic traces. That structure fits within about 3 chips, but it loses dendritic integration and most of the spike timing.

The 64-chip search did not use its extra chips. Every partition that AMES's greedy partitioner produced for the full 12-compartment structure exceeded the 7 I/O cells of some chip (the I/O-aware partition of 9 December removes this; see the update above):

- inter-chip cable couplings;
- converter crossings between the FPAA and the FPGA;
- event lines.

So the I/O cells, not the op-amps, bound the search.

The functional search reached a hardware-feasible point (d-func: 3 chips, 90x faster than real time, 6.6 mJ per biological second). It did not meet the functional constraint (training-split mismatch 1.88).

### Time multiplexing (spec section 4, SIMULATED)

| Variant | Dedicated continuous | Reconfigurable persistent: overhead / latency | Time-multiplexed: structures per circuit (swap overhead) |
|---|---|---|---|
| (b), (c), (d-bio) at or near real time | 1 structure | 0.5 % / 5 us (state retention UNVERIFIED) | below 1 (84-93 % overhead): does not pay |
| (d-func), 90x faster | 1 structure | 0.5 % / 0.45 ms | 2.3 structures, with 97 % of hardware time spent swapping state through the I/O cells |

The time-multiplexing figures assume 1 ms slices, an external ADC capture of 2 us per state variable, and full reconfiguration under 100 us. Even at 90x acceleration, capturing and restoring state through 7 I/O cells consumes almost all the gain. Without a way to read and preload integrator state directly, time multiplexing on the AN231E04 is not a route to capacity.

## Where the error comes from (attribution, SIMULATED)

The structures of (b) and (c) were re-simulated on the held-out split, with one class of switched-capacitor non-ideality enabled at a time. The device instance is mismatch seed 1, which differs from the instance in the main table, so the "all" rows differ slightly from it. Command: `ames evaluate --budget full --heldout --variant b|c [--ideal] [--disable ...]`.

The bio and func columns are the worst normalised error; 1.0 is the acceptance limit.

| Structure, enabled non-idealities | bio | func | Gamma mean / min | soma mV | dend mV | F-I | dend-int | PRC | bio verdict | func verdict |
|---|---|---|---|---|---|---|---|---|---|---|
| (b)/(c) ideal continuous-time circuit | 0.46 | 0.23 | 0.96 / 0.91 | 0.11 | 0.08 | 0.00 | 0.00 | 0.00 | PASS | PASS |
| (b) clocking only (real time) | 1.35 | 0.55 | 0.82 / 0.78 | 0.60 | 0.37 | 0.05 | 0.01 | 0.02 | fail | PASS |
| (b) + capacitor/SAR/LUT/event quantisation | 2.81 | 0.80 | 0.76 / 0.68 | 0.81 | 0.56 | 0.05 | 0.09 | 0.28 | fail | PASS |
| (b) + capacitor mismatch | 1.10 | 0.55 | 0.80 / 0.78 | 0.62 | 0.48 | 0.04 | 0.06 | 0.00 | fail | PASS |
| (b) + op-amp offsets (auto-null on) | 1.59 | 0.79 | 0.76 / 0.68 | 0.63 | 0.55 | 0.04 | 0.05 | 0.10 | fail | PASS |
| (b) + op-amp noise | 1.41 | 0.58 | 0.83 / 0.77 | 0.55 | 0.37 | 0.07 | 0.02 | 0.06 | fail | PASS |
| (b) all non-idealities | 3.39 | 1.12 | 0.71 / 0.55 | 0.90 | 0.72 | 0.09 | 0.18 | 0.34 | fail | fail |
| (b) + offsets with auto-null **off** (3 mV typical) | 4.43 | 2.21 | 0.26 / 0.12 | 1.58 | 3.12 | 0.13 | 0.48 | 0.07 | fail | fail |
| (b) all, auto-null off | 3.79 | 1.89 | 0.31 / 0.24 | 1.65 | 3.13 | 0.16 | 0.51 | 0.03 | fail | fail |
| (c) clocking only | 1.23 | 0.50 | 0.83 / 0.80 | 0.45 | 0.31 | 0.05 | 0.01 | 0.02 | fail | PASS |
| (c) + quantisation (incl. 12-bit converters) | 3.95 | 0.95 | 0.78 / 0.62 | 0.96 | 0.93 | 0.07 | 0.28 | 0.40 | fail | PASS |
| (c) + mismatch | 1.46 | 0.68 | 0.81 / 0.73 | 0.76 | 0.42 | 0.06 | 0.18 | 0.13 | fail | PASS |
| (c) + offsets (auto-null on) | 1.32 | 0.39 | 0.88 / 0.85 | 0.46 | 0.33 | 0.04 | 0.01 | 0.07 | fail | PASS |
| (c) + noise | 1.42 | 0.50 | 0.85 / 0.80 | 0.50 | 0.33 | 0.05 | 0.02 | 0.01 | fail | PASS |
| (c) all non-idealities | 5.31 | 0.28 | 0.90 / 0.89 | 1.00 | 0.90 | 0.13 | 0.38 | 0.53 | fail | PASS |

What the table shows:

- **The circuit IR and generator lose no fidelity.** The same structure as an ideal circuit passes both verdicts.
- **Real-time switched-capacitor clocking alone costs about one tolerance.** The slow AARNN time constants force slow clocks for some blocks, and Gamma at the worst stimulus falls just below 0.80.
- **Quantisation is the largest single loss.** It comes from the 8-bit capacitor ratios, the 8-bit SAR in the soma squarer, the 8-bit LUT gates and 8-bit event amplitudes. It mainly damages dendritic integration and the perturbation response.
- **Without auto-null, offsets dominate everything.** At the datasheet's 3 mV typical offset, scaled by the soma integrator's input coefficient, rheobase moves and Gamma falls to about 0.3. Auto-null (250 uV) is a precondition for any biological use of this device.
- **The hybrid keeps input/output behaviour but not biology.** With all non-idealities (c) stays functionally equivalent (Gamma 0.90) yet fails biological fidelity, through perturbation response and dendritic integration.

## GNAT inside the neuron: proposals, then verification

The explorer's GNAT code, applied inside the neuron, ran on the training responses:

- Nodes are afferents, the 12 compartments and the soma.
- Delivery edges are in expected millivolts.
- The kernel is 2 ms with a 0.25 ms tick.
- The threshold was calibrated against circular-shift controls (calibrated 0.37).

It found 34 short threads, none of depth above 1, and **none reached the soma**. The somatic spikes of this neuron come from many weak, summed deliveries, so no single compartment event dominates the next.

GNATs therefore gave no evidence for removing proximal compartments. They did mark the apical branches' outer compartments as outside every thread, and proposed two candidates:

| Candidate | Compartments kept | Ideal-structure verdict (held-out) | Functional | Chips if built (SC) |
|---|---|---|---|---|
| `gnat-lump-low-participation`: lump both apical branches to one compartment each | [3, 3, 1, 1] (8) | **fail** (bio mismatch 3.27: Gamma, dendrite RMSE, dendritic integration) | fail (1.53) | 20 |
| `gnat-minimum-tier`: one compartment per branch, same-class branches shared | 2 | **fail** (5.55) | fail (2.04) | 7 |

AMES rejected both. The first candidate fails mainly on the held-out dendritic-integration test, which stimulates an **apical** branch. The training data never drove that branch hard, so its low thread participation was absence of evidence, not evidence of absence.

This is the GNAT continuation working as intended: GNATs propose, and AMES verifies on unseen stimuli before any tier is programmed onto an FPAA. The minimum verified tier for this neuron is the full 12-compartment structure.

## Answer (with caveats)

**How many biologically faithful compartments, neurons or microcircuits fit one AN231E04?**

For this neuron, at the stated thresholds and in simulation, the **verified answer is zero**.

- No implementation passed the biological-fidelity verdict on held-out stimuli, whether or not it fitted the hardware.
- The closest were (b) and (c). They keep all 12 compartments and fail by 1.2-1.5x tolerance on spike timing, adaptation and the perturbation response.
- Even if they had passed, neither fits the device as partitioned. The I/O cells overflow on most chips, and (c) also needs about 7 small FPGAs of the assumed size.

The structure itself is not the problem. The same structure as an ideal continuous-time circuit passes both verdicts (bio mismatch 0.46). The loss comes from the device class:

- 8-bit capacitor ratios, the SAR multiplier and the LUTs (the largest share);
- real-time switched-capacitor clocking of AARNN's slow time constants;
- residual offsets, noise and mismatch.

These shares are in the attribution table above. Without auto-null, the 3 mV offsets alone destroy even the input/output behaviour.

**Functional equivalence only (input/output spikes, not biological mimicry).**

*Update, 9 December 2026.* With the I/O-aware partition and the time-multiplexed FPGA model, (c) is hardware-feasible on the measured Pi.Ka device. **The verified functional capacity is 0.167 neurons per AN231E04**: 6 chips per neuron, 1.09 J per biological second, 1.03 W in real time, a 0.73 ms spike-time error, Gamma 0.83. It holds on 4 of 5 simulated device instances, with worst minimum Gamma 0.58 against the 0.60 limit, so it is not yet robust. It also depends on the ASSUMED FPGA architecture. With one dedicated FPGA region per digital block, (c) needs 7.7 small FPGAs and does not fit. For scale only, the extrapolation tool now issues a number: 6 x 10^11 devices, about 1.0 x 10^11 W in real time and US$2.3 x 10^13 for 10^11 neurons.

The original run's figures follow. (b) and (c) preserved the I/O behaviour on the main device instance:

| Design | Chips per neuron | Neurons per AN231E04 | Reference compartments per chip | Energy per biological second | Real-time FPAA power | Spike-time error | Gamma |
|---|---|---|---|---|---|---|---|
| (c) | 4 | 0.25 | 3.25 | 0.94 J (FPGA terms ASSUMED) | 0.89 W | 0.69 ms | 0.80 |
| (b) | 28 | 0.036 | 0.46 | 6.7 J | 6.7 W | 0.60 ms | 0.77 |

These are **upper bounds**, not capacity:

- neither design is hardware-feasible as partitioned;
- neither is robust (3 of 5 and 4 of 5 device instances pass);
- the hardware-feasible design the search found (d-func, 3 chips, 6.6 mJ per biological second at 90x acceleration) does not preserve the I/O behaviour.

**Extrapolation (spec section 5).**

With no verified per-device capacity, AMES does not issue a device count for 100 billion neurons. The tooling does it the moment a design passes: `resource_estimator::extrapolate`, capacity taken from the cheapest hardware-feasible passing implementation.

For scale only, the functional upper bound of (c) would mean:

- 4 x 10^11 AN231E04 devices;
- about 9 x 10^10 W in real time;
- about US$1.6 x 10^13;
- before interconnect, routing, host and FPGA fabric.

That is a statement about this device class at this neuron's level of detail, not about FPAAs in general.

**Timing accuracy.**

- Where the circuits keep their structure, spike-time errors of matched spikes are 0.6-0.7 ms (b, c).
- The digital engine step (a) gives 1.0 ms.
- Clock-limited timing resolution (comparator 0.13 us, events 10 us at real time) is not the limiting factor. The error comes from the realised dynamics.

**What it would take to change the answer:**

1. **More I/O, or a smarter partition.**
   - *Done in simulation (9 December):* the I/O-aware partition with move and swap repair fits the full structures. A min-cut partition could still save chips.
   - A device family with more analogue I/O per configurable block.
   - Measuring whether Type-2 bypass cells can carry inter-chip links.
2. **Finer parameters.**
   - The 8-bit capacitor ratios and SAR/LUT quantisation dominate the error. A device with finer coefficients, or a continuous-time FPAA (`FpaaDevice` is a trait), should be tested next.
   - So should multi-stage ratio networks for the slow time constants.
3. **Calibration on real silicon.** Offsets and gain trims measured on the crowpi2 Pi.Ka, then rerun the experiment with the `HardwareCalibrator` and `PikaHil` paths implemented.
4. **Longer and smarter searches.** A surrogate model behind the `Surrogate` hook, more generations, and island search seeded with partitions that respect the I/O limits.

Even with every fix, AMES keeps the two verdicts separate. A circuit that only preserves spikes will be reported as functionally equivalent, never as biological mimicry.

## Caveats

- **The hardware is simulated.** The AN231E04 resources, clocks, offsets, noise, quantisation and power come from cited datasheet figures. The capacitor count per CAM, the unit capacitance and the use of Type-2 bypass cells as analogue links are ASSUMED. The FPGA energy and size and the 12-bit converters are also ASSUMED. Real silicon will differ, especially in settling, finite op-amp gain and temperature.
- **The partitioner is a heuristic.** Since 9 December it repairs first-fit packing with local moves and swaps until every chip's I/O cells fit. It is not a min-cut optimum and may use more chips than needed.
- **The FPGA is ASSUMED.** The default model is one time-multiplexed iCE40 UP5K-class FPGA. With a dedicated region per digital block, the hybrid does not fit.
- **The searches are short.** Each search ran 24 generations x 32 genomes (about 750 evaluations). The functional and 4-chip searches never reached a feasible point. A longer search, a surrogate model or a better seeded start could find one. Absence of a solution is not proof that none exists.
- **The thresholds are strict and stated.** The reference is deterministic, so there is no intrinsic trial-to-trial variability to normalise Gamma by. Under the thresholds used against noisy recordings (Gamma around 0.6-0.8), (b) and (c) would pass more metrics. The biological verdict would still fail on adaptation (both variants) and, for (c), on the perturbation response.
- **The reference is AMES's multi-compartment extension of AARNN, not the production engine.**
  - The engine's neurons are point neurons, so variant (a) measures how well the *AMES multi-compartment equations* hold up at the engine's 1 ms step.
  - It fails mostly through spike timing. Izhikevich sub-steps of 0.5 ms and Jacobi cable coupling at 1 ms both shift spikes by about 1 ms.
  - This says nothing about the engine's point-neuron accuracy at its own step.
- **No live hardware was used.** No FPAA board was driven or programmed. The crowpi2 Pi.Ka is the place to replace these numbers with measurements (gap assessment, section 7).

## Reproduce

```bash
cargo build -p aarnn-ames
systemd-run --user --scope -p MemoryMax=12G ./target/debug/ames experiment first \
  --budget full --seed 1 --threads 15 --max-chips 4 --out /tmp/ames-first --registry /tmp/ames-registry
# the 9 December re-run, per device profile:
./target/release/ames experiment first --budget full --seed 1 --threads 8 --max-chips 4 \
  --device pika-measured --out /tmp/ames-first-pika --registry /tmp/ames-registry-pika
# attribution rows:
./target/debug/ames evaluate --budget full --heldout --seed 1 --variant b --disable mismatch,offsets,noise
./target/debug/ames gnat --budget full --seed 1
./target/debug/ames registry --root /tmp/ames-registry verify
```

The integration test `cargo test -p aarnn-ames --test first_experiment` runs the same pipeline at a small budget.
