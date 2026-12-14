# Gap junctions and the volume-transmission field on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_gap_junction.rs`, which reuses the synaptic-filter and STP section simulators. Three inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`); `FilterBilinear` low-pass sections on their own down to a 62.7 Hz CAB clock (tau up to 4.07 s, 9 Dec 2026); and the integrator leak bound (2 ± 2 Cout units × Hz). The SumInv summing stage is in no decoded design; it, the converters and phase-locked host writes are ASSUMED. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

Electrical synapses couple neighbouring cells, most densely the inhibitory interneurons that pace cortical rhythms, and neuromodulators reach cells by diffusing through the extracellular space. The engine models both in one kernel (`FpaaKernel::GapJunctionField`). This harness asks:

- **Engine form.** Can the AN231E04 carry the engine's coupling and field closely enough to pass the functional verdict on held-out inputs, and at what cost per chip?
- **Biology.** How far is the engine's kernel from ohmic, reciprocal gap junctions and a field that a release builds and uptake clears, and can the chip carry the biological form?
- **Honest home.** Where is the host the right place for this kernel?

The engine kernel is not changed here. Biological forms are PROPOSED engine-fidelity items for the user to decide.

## The kernel

Every hidden layer, after the chemical synaptic current and before the active dendrites, the Runner adds an electrical-coupling current to each cell and then multiplies each cell's current by a volume-transmission factor (`src/runner.rs:15062-15075`):

```text
gap_j    = g sum_i w_ij (v_i - v_j) / sum_i w_ij        w_ij = 1 - d_ij / R   (0 < d_ij <= R)
factor_j = clamp(1 + s tone/3 sum_src exp(-d_sj^2 / 2 R_f^2), 0.5, 2.5)        (d_sj <= R_f)
I_j     <- (I_j + gap_j) factor_j
```

| Item | Where |
|---|---|
| local coupling | `aarnn::dynamics::apply_local_gap_junction_coupling`, `src/aarnn/dynamics.rs:309` |
| mean-field fallback (no geometry) | `apply_gap_junction_mean_field`, `src/aarnn/dynamics.rs:287` |
| layer wrapper, inhibitory-only mask | `Runner::apply_gap_junction_coupling_layer`, `src/runner.rs:4407` |
| field | `volume_transmission_factors_from_positions`, `src/aarnn/dynamics.rs:434`; sources are the neuromodulatory cells active at the step, tone the mean of dopamine, ACh and serotonin (`src/runner.rs:4456-4521`) |
| human biomimicry profile | g 0.02, R 0.2, inhibitory cells only; s 0.1, R_f 0.35 (`src/config.rs:2019-2025`) |
| GA ranges | g 0-0.08, R 0.03-0.4, s 0-0.3, R_f 0.1-0.8 (`src/ga.rs:5217-5223`) |
| FPAA catalogue | `05_gap_junction_field.okika.json`: couplers between membrane nodes, a bias mesh for the field |

Both terms are memoryless: each step's coupling current depends only on that step's membrane potentials, and each step's field only on the sources active at that step. Connectome electrical synapses take a separate path (`implicit_gap_currents`, a backward-Euler solve, `src/runner.rs:27170`); they are not this kernel.

The harness's cluster is three inhibitory cells in a chain: cells 0 and 1 are 0.5 R apart, cells 1 and 2 about 0.77 R, and cells 0 and 2 beyond R. Two neuromodulatory sources lie within R_f of every cell. The reference is the engine's own functions, called step by step; a test checks that the coupling is linear and that the harness's matrix reproduces it.

## The biology

**Gap junctions are resistors between cells.** A junction of conductance `G_ij` passes `I = G_ij (V_i - V_j)` into cell j and the same current out of cell i (Bennett & Zukin 2004; Connors & Long 2004). Each cell's total coupling current is the sum over its junctions:

```text
I_j = sum_i G_ij (V_i - V_j)          G_ij = G_ji
```

- **Reciprocity.** Neocortical fast-spiking and low-threshold-spiking interneurons are coupled symmetrically in paired recordings (Galarreta & Hestrin 1999; Gibson, Beierlein & Connors 1999). Their junctions are made of connexin 36, whose channels are only weakly sensitive to the transjunctional voltage (Srinivas et al. 1999): over physiological voltages the junction is ohmic.
- **Rectification exists elsewhere.** Some electrical synapses pass current better one way: the crayfish giant motor synapse (Furshpan & Potter 1959) and the heterotypic club endings on the goldfish Mauthner cell (Rash et al. 2013). The reference here is non-rectifying; a rectifying reference is an open item.
- **More partners, more current.** A cell with more junctions loses more current to its neighbours. Interneurons couple to many partners within about 200 µm (Amitai et al. 2002).

The harness keeps everything else equal to the engine: the junction conductances are `g w_ij` (the engine's distance weights, unnormalised) divided by the cluster's mean summed weight, so that the mean total coupling per cell equals the engine's.

**The field is built by release and removed by uptake.** A neuromodulator released at a site diffuses through the extracellular space, slowed by its tortuosity, and is removed by transporters (Nicholson & Syková 1998; Syková & Nicholson 2008). For dopamine in the striatum, uptake follows Michaelis-Menten kinetics with Km about 0.2 µM and Vmax about 4 µM/s in the dorsal striatum (Wightman's group, e.g. Wu et al. 2001); below Km it is first order with a time constant Km / Vmax of about 50 ms. A single release therefore leaves a concentration that persists for tens of milliseconds and reaches a few micrometres to tens of micrometres (Cragg & Rice 2004; Rice & Cragg 2008).

The harness's biological field keeps the engine's spatial profile, tone and clamp, and replaces the one-step field with a first-order clearance kernel of unit area:

```text
c_j <- d_c c_j + (1 - d_c) sum_src exp(-d_sj^2 / 2 R_f^2)      d_c = exp(-dt / tau_c), tau_c 50 ms
factor_j = clamp(1 + s tone/3 c_j, 0.5, 2.5)
```

Unit area means one release gives the same total exposure as the engine's one-step field (ASSUMED: the engine's field has no units of concentration to map). Receptor and second-messenger kinetics, which are slower still, are not modelled.

## Circuits

| Class | On the chip | On the host | Per cluster |
|---|---|---|---|
| suminv | one SumInv stage per cell: the coupling current as capacitor-ratio weights on the three membrane potentials | the field; the membrane potentials written each step (centred: minus the cluster mean) | 3 op-amps, 6 I/O cells |
| field-sections | one `FilterBilinear` section per cell holding the field's clearance, fed with the host's release deposits | the coupling; the factor from each read | 3 op-amps, 6 I/O cells |
| full | both | the factor | 6 op-amps, 12 I/O cells |

- **The SumInv weights.** Each cell's output is `sum_i C_ji v_i` with `C` the coupling matrix (the engine's normalised one, or the biology's conductances with the diagonal minus the row sum). The weights are capacitor ratios on the 8-bit lattice (`best_ratio`, 1/255 to 255), each with 0.1 % mismatch; the op-amp's offset enters through the stage's noise gain. A SumInv takes at most four inputs (`max_inputs_per_opamp`), so a cell can have at most three partners on one stage.
- **Centred inputs.** The coupling is blind to a common offset, so the host can write each membrane potential minus the cluster mean. The resting potential (-65 mV) then no longer fills the DAC's range, and a residual in the realised row sum no longer multiplies it.
- **The engine's field stays on the host.** It has no time course: on the chip it would be a weighted sum of source bits, which the host computes with two multiply-adds per cell.
- **The field sections** follow the STP harness's sections: deposits in engine units, a decimated section written once per block with the block's decay-weighted sum, and the host's bilinear completion and between-tick prediction.

Class names add the converters as `/<bits>-bit`, `/centred`, and `/synced` or `/free` for the field sections' host writes.

## Method

The method follows the STP and NMDA-gate harnesses.

- **Suites.** The training and held-out suites use disjoint seed namespaces and different statistics; the tests check that both are deterministic.
  - **Training:** probes of ±7 mV; fluctuating membranes around -62 mV (4 mV, 30 % shared, 4 Hz spikes) with 4 Hz sources; 6 Hz subthreshold oscillations 40° apart; 6 isolated releases at tone 3; 60-120 Hz source bursts at tone 2.
  - **Held-out:** probes of ±10 mV; membranes around -65 mV (3 mV, 50 % shared, 6 Hz spikes) with 6 Hz sources at tone 0.8; 10 Hz oscillations at tone 1.2; 8 isolated releases at tone 2.5; 80-160 Hz bursts at tone 3.
  - **Probes:** each cell in turn is held 50 ms at rest ± dv while the others stay at rest, as in a paired recording. The current into each other cell over the difference is the junction conductance into it.
- **Device.** Capacitor-ratio mismatch (0.1 %, 1 sigma), auto-nulled op-amp offsets, switched-capacitor noise, the measured integrator leak drawn per section, host write latency (measured) and jitter (20 µs, ASSUMED), converter quantisation and clipping at the rails.
- **Tuning.** Coordinate descent on the training suite only, against the form the class realises: the field sections' clock on the synaptic filter's lattice and the headroom (1.2, 1.5, 3, 6). The score is the worst metric-to-threshold ratio over 8 device instances from the training namespace; a hardware-rule violation scores worse than any realisable design, and a functional failure ranks after every pass (`FUNCTIONAL_FAIL_RANK`).
- **Verdicts.** Held-out, over 8 other device instances, from one simulation per stimulus scored twice. A design with a violation passes nothing. All thresholds are PROPOSED.
  - **Functional (against the engine):** coupling currents, RMS error over the engine's range on each stimulus (floored at the current of a 10 mV difference), and field factors, RMS error over the engine's range (floored at s/3, one source at zero distance at tone 1); worst stimulus, at most 5 % each.
  - **Biological (against the biology):**

    | Check | Measure | Threshold |
    |---|---|---|
    | Coupling | coupling-current NRMSE against the biology, worst stimulus | 5 % |
    | Conductance | junction conductances from the probes, relative; an absent junction against the mean conductance | 5 % |
    | Reciprocity | `(G_ij - G_ji) / mean` per coupled pair, against the biology's (zero) | 0.05 |
    | Field tau | decay of the factor after an isolated release, each system against its own fit | 5 % |
    | Field area | time-integrated factor after an isolated release, relative | 5 % |

## Findings

All findings are SIMULATED. Each pass count is over 8 held-out device instances; the worst metric-to-threshold ratio is in brackets (below 1 passes). "Per chip" counts three-cell clusters.

| Design | Functional (vs engine) | Biological (vs biology) | Per chip | Op-amps, I/O cells |
|---|---|---|---|---|
| suminv/engine/16-bit | 8/8 (0.20) | 0/8 | 1 | 3, 6 |
| suminv/engine/12-bit | 8/8 (0.20) | 0/8 | 1 | 3, 6 |
| suminv/engine/10-bit | 8/8 (0.28) | 0/8 | 1 | 3, 6 |
| suminv/engine/10-bit/centred | 8/8 (0.26) | 0/8 | 1 | 3, 6 |
| suminv/bio/16-bit | 0/8 (1.77) | 8/8 (0.29) | 1 | 3, 6 |
| suminv/bio/12-bit/centred | 0/8 (1.77) | 8/8 (0.23) | 1 | 3, 6 |
| field-sections/bio/16-bit/synced | 0/8 (1.76) | 8/8 (0.05) | 1 | 3, 6 |
| field-sections/bio/12-bit/synced | 0/8 (1.76) | 8/8 (0.18) | 1 | 3, 6 |
| field-sections/bio/16-bit/free | 0/8 (1.76) | 6/8 (1.96) | 1 | 3, 6 |
| full/bio/16-bit/synced | 0/8 | 0/8 (violation) | 0 | 6, 12 |

### 1. The engine's coupling fits on SumInv stages, but the host is its honest home

The engine-form SumInv cluster passes the functional verdict on every instance, down to 10-bit converters (coupling NRMSE 1.41 %, worst ratio 0.28). Centring the inputs on the cluster mean helps a little at 10 bits (0.26). The 8-bit capacitor-ratio lattice realises the weights (0.7831, 0.5327 and 0.2510 of full scale for the default matrix); the converters, mismatch and offsets set the residual error.

It still belongs on the host:

- **The coupling is memoryless.** Each step's current depends only on that step's membrane potentials. The chip holds no state the host would otherwise have to keep.
- **The chip costs more host work than it saves.** A three-cell cluster on the host is 9 multiply-adds per step. On the chip it is 3 DAC writes and 3 ADC reads per step, through external converters (the Pi.Ka has no ADC path), with the host latency on every step.
- **The SumInv stage is in no decoded design.** Its layout, its input limit (4 per op-amp, so at most 3 partners per cell) and its weights are modelled, not seen.
- **One cluster per chip.** Each cell takes two analogue I/O cells, so 6 of the 7 hold one cluster of three. A cortical interneuron has tens of coupled partners; a cluster that size does not fit any one chip.

The chip pays for the coupling only when the membranes it couples are on the same chip. No bio-faithful on-chip membrane design exists yet ([gap-assessment.md](gap-assessment.md)).

### 2. The engine's coupling is neither ohmic nor reciprocal

The engine divides each cell's coupling by its own summed weight, so every cell receives the same total coupling `g`, whatever its partners. The probes show what that costs (digital, before any hardware):

| Into cell | From 0 (engine / biology) | From 1 | From 2 |
|---|---|---|---|
| 0 | - | 0.0200 / 0.0204 | 0 / 0 |
| 1 | 0.0136 / 0.0204 | - | 0.0064 / 0.0096 |
| 2 | 0 / 0 | 0.0200 / 0.0096 | - |

- **Reciprocity breaks.** Cell 2 receives 0.0200 per mV from cell 1 but sends only 0.0064 back: asymmetry 103 % of the mean conductance against the 5 % threshold. A real junction is one set of channels; the current leaving one cell is the current entering the other. The engine's normalisation lets the coupled pair exchange unequal currents, so charge is not conserved across the junction.
- **Partner count stops mattering.** Cell 1, with two partners, loses no more current per mV than cells 0 and 2 with one each (0.0200 each); in the biology it loses 0.0300 and the end cell loses 0.0096. The worst conductance error is 108 %.
- **The waveforms are close.** Over the held-out drives the engine's coupling current departs from the biology's by 5.88 % (NRMSE), just above the threshold. The differences are in the matrix more than in the traces, which is why the probes, not the drives, decide the verdict.

### 3. The engine's field has no time course

The engine's field lasts exactly the step in which a source is active. After an isolated release the factor returns to 1 at the next step, so its decay constant is undefined against the biology's 50 ms (ratio infinite). The total exposure nearly matches by construction (area error 0.69 %). The biology against the engine: coupling 8.82 %, field 6.60 % (functional ratio 1.76). A design that realises the biology therefore cannot pass the functional verdict, and the reverse; the verdicts are kept apart.

### 4. The chip carries the biological form, best as field sections

- **Ohmic coupling on SumInv stages** passes the biological verdict on every instance: conductance error 0.17 % and asymmetry 0.25 % at 16 bits; 0.45 % and 0.63 % at 12 bits with centred inputs (worst ratio 0.23). Capacitor mismatch is the residual asymmetry. The same cautions as finding 1 apply: memoryless, undecoded, one cluster per chip.
- **The field's clearance on `FilterBilinear` sections** passes with the most margin (worst ratio 0.05 at 16 bits). The tuner chose a 66.7 Hz CAB clock (SYS divider 480, CAB divider 500), just above the measured 62.7 Hz floor: one tick every 15 engine steps, with the host completing the bilinear sum and predicting between ticks. Codes Cin 112, Cint 143, Cout 50 realise tau 50.4 ms. At 12 bits the tuner moves to 83.3 Hz (12 steps per tick; Cin 86, Cint 107, Cout 29; tau 50.2 ms) and still passes (0.18). These are the decoded and measured section type, so this is the design a hardware window could test.
- **Free-running host writes fail.** Without a phase lock the tuner falls back to a 4 kHz clock with a 1-unit output capacitor, and the field area errs by up to 9.8 % (6/8, worst 1.96).
- **Both together do not fit one chip.** Six sections need 12 analogue I/O cells against the chip's 7 (violation). Coupling and field go on separate chips, or the coupling stays on the host.

The field is a real time course, so it is the part of this kernel where the chip holds state. On the host it is still one multiply-add per cell per step; the chip earns its place only when the network it modulates runs on the FPAA.

### 5. The verdicts do not depend on g or s inside the clamp

At the GA's strong corner (g 0.08, s 0.3; `summary-g-0.08-s-0.3.md`) every pass count and every ratio is identical to the default. Only the matrices and the output full-scales scale. The coupling is linear in g and every metric is normalised by its kernel's range; the field is linear in s while the clamp is inactive (with two sources and a held-out tone of at most 3, the factor stays below 1 + 0.3 · 3/3 · 2 = 1.6, under the 2.5 ceiling, and never falls below 1). A field strong enough to reach the clamp would make the factor nonlinear; no such run was made.

## Recommended designs

**For the engine as it stands: the host.** The coupling and the field are memoryless; the host computes both exactly with 9 multiply-adds per three-cell cluster and two per cell for the field. If the coupling must be on the chip (a network whose membranes are on the same chip), `suminv/engine/12-bit` passes the functional verdict 8/8 (worst ratio 0.20) at one cluster per chip, with the SumInv layout undecoded.

**For the biology (PROPOSED, the user's decision): ohmic coupling on the host and `field-sections/bio/16-bit/synced` for the field.**

| Item | Value |
|---|---|
| Section clock | 66.7 Hz (SYS divider 480, CAB divider 500; one tick per 15 engine steps) |
| Codes | Cin 112, Cint 143, Cout 50 (tau 50.4 ms against 50 ms) |
| Headroom | 1.2 times the training range |
| Converters | 16-bit DAC and ADC (ASSUMED external); host writes phase-locked to the CAB clock (ASSUMED) |
| Host | the coupling (9 multiply-adds), the deposits, the factor and clamp, bilinear completion and prediction |
| Per chip | one three-cell cluster (analogue I/O cells) |
| Verdicts | biological 8/8 (worst ratio 0.05); functional 0/8 by design |

With 12-bit converters, `field-sections/bio/12-bit/synced` passes 8/8 at 83.3 Hz (0.18). Any hardware layout for these sections is undecoded beyond the measured `FilterBilinear` section on its own; a hardware window must keep at most one decoded byte off the validated design at a time. No hardware action was taken.

## Proposed engine-fidelity items (for the user to decide)

The engine kernel is unchanged. Two changes are proposed:

1. **Ohmic, reciprocal coupling.** Replace the per-cell normalisation with a fixed conductance per junction:

   ```text
   gap_j = sum_i G_ij (v_i - v_j)      G_ij = G_ji = g w_ij / mean_k(sum_i w_ik)
   ```

   - **Restores:** reciprocity (current conservation across each junction) and more coupling for cells with more partners, as in coupled interneuron networks.
   - **Costs:** nothing on the CPU (the same sums, without the division); the mean summed weight is computed once per geometry.
   - **Changes:** hub cells lose more current and end cells less; tuned networks would need retuning. The mean-field fallback (no geometry) would need the same treatment.

2. **A field with clearance.** Give each cell a clearance state, fed by the release sum and decaying with uptake:

   ```text
   c_j <- d_c c_j + (1 - d_c) sum_src exp(-d_sj^2 / 2 R_f^2)      d_c = exp(-dt / tau_c)
   factor_j = clamp(1 + s tone/3 c_j, 0.5, 2.5)
   ```

   - **Restores:** neuromodulation that persists for tens of milliseconds after a release, so a release can overlap the spikes it modulates.
   - **Costs:** one state and one multiply-add per cell per step.
   - **Changes:** the factor lags the source spikes; the total exposure is unchanged. One tau for the mixed tone is a simplification (see Limits); per-modulator clearance would be three states per cell.

## Limits

- **Cluster size.** Three cells in a chain. Real interneuron networks couple each cell to tens of partners; the chip cannot hold a cluster that size, and the host has no such limit.
- **Ohmic junctions only.** The reference has no rectification, no transjunctional-voltage gating and no junction plasticity (for example activity-dependent changes of Cx36 coupling). Each is a further reference, not tested.
- **No diffusion dynamics.** Both forms keep the engine's static Gaussian spatial profile. Real volume transmission spreads in time as it diffuses (Nicholson & Syková 1998); the reference has clearance only.
- **One clearance constant.** The engine's tone mixes dopamine, acetylcholine and serotonin, which are cleared by different mechanisms (DAT, acetylcholinesterase, SERT) at different rates. The 50 ms reference is the striatal dopamine figure; applying it to the mix is ASSUMED. Uptake is taken below Km (first order); Michaelis-Menten saturation at high release is not modelled.
- **Receptors.** Receptor binding and second-messenger kinetics, slower still than clearance, are not modelled.
- **Mean-field fallback and connectome junctions.** The fallback without geometry and the connectome's implicit gap currents (`implicit_gap_currents`) were not run.
- **Device.** The SumInv stage, the converters and phase-locked writes are ASSUMED; leak, write latency and the section clock floor are measured. Nothing was programmed.

## Metrics are PROPOSED

Every metric and threshold here is new and PROPOSED; no existing verdict or metric definition was changed. Points for the user to decide:

- **The floors.** The coupling NRMSE is floored at the current of a 10 mV difference (`g · 10 mV`); the field NRMSE at `s/3`. Both stop a quiet stimulus from failing on noise.
- **Absent junctions.** A junction absent in the reference is scored against the mean conductance, so a spurious coupling of 5 % of the mean fails.
- **The field tau.** Each system is fitted on its own decay; the engine's undefined tau scores infinite. An alternative is to score the decay at fixed delays.
- **Combined ratio in the digest.** The digest's per-instance ratio is the larger of the functional ratio against the engine and the biological ratio against the biology. No design passes both, so every ratio here is at least 1.76; the engine-form designs carry the capped 1e9 of the undefined field tau. The pass counts are the verdicts.

## Open items

- **Hardware.** Nothing was programmed or measured for this kernel. The field sections are the decoded type and the only HIL path: one at a time on a spare CAB of a primary design that already holds a `FilterBilinear` section, programmed by the operator. The SumInv stage needs decoding before any coupling design can be tried. A hardware window must keep at most one decoded byte off the validated design.
- **Larger clusters and multi-chip coupling.** A cluster that spans chips needs its membrane potentials on both; the converter and latency cost was not modelled.
- **References.** Per-modulator clearance, rectifying junctions and Cx36 plasticity are possible further references.
- **Clamp corner.** A field strong enough to reach the 2.5 clamp was not run.

## References

Numerical values marked † were taken from the cited papers as recalled and were not re-checked against the source text in this work.

- Amitai Y, Gibson JR, Beierlein M, Patrick SL, Ho AM, Connors BW, Golomb D (2002). The spatial dimensions of electrically coupled networks of interneurons in the neocortex. *J Neurosci* 22:4142-4152. (Coupling within about 200 µm†.)
- Bennett MVL, Zukin RS (2004). Electrical coupling and neuronal synchronization in the mammalian brain. *Neuron* 41:495-511.
- Connors BW, Long MA (2004). Electrical synapses in the mammalian brain. *Annu Rev Neurosci* 27:393-418.
- Cragg SJ, Rice ME (2004). DAncing past the DAT at a DA synapse. *Trends Neurosci* 27:270-277.
- Furshpan EJ, Potter DD (1959). Transmission at the giant motor synapses of the crayfish. *J Physiol* 145:289-325.
- Galarreta M, Hestrin S (1999). A network of fast-spiking cells in the neocortex connected by electrical synapses. *Nature* 402:72-75.
- Gibson JR, Beierlein M, Connors BW (1999). Two networks of electrically coupled inhibitory neurons in neocortex. *Nature* 402:75-79.
- Nicholson C, Syková E (1998). Extracellular space structure revealed by diffusion analysis. *Trends Neurosci* 21:207-215.
- Rash JE et al. (2013). Molecular and functional asymmetry at a vertebrate electrical synapse. *Neuron* 79:957-969.
- Rice ME, Cragg SJ (2008). Dopamine spillover after quantal release: rethinking dopamine transmission in the nigrostriatal pathway. *Brain Res Rev* 58:303-313.
- Srinivas M et al. (1999). Functional properties of channels formed by the neuronal gap junction protein connexin36. *J Neurosci* 19:9848-9855.
- Syková E, Nicholson C (2008). Diffusion in brain extracellular space. *Physiol Rev* 88:1277-1340.
- Wu Q, Reith MEA, Wightman RM, Kawagoe KT, Garris PA (2001). Determination of release and uptake parameters from electrically evoked dopamine dynamics measured by real-time voltammetry. *J Neurosci Methods* 112:119-133. (Km about 0.2 µM†, Vmax about 4 µM/s in dorsal striatum†; the 50 ms clearance constant is Km/Vmax and is the harness's derivation.)

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel gap-junction-field --out D [--strength 0.02] [--field-strength 0.1] [--clearance-ms 50]
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8). The summaries in [results/gap-junction-field-2026-12-10](results/gap-junction-field-2026-12-10/) reproduce byte for byte.
- **Corner.** `--strength 0.08 --field-strength 0.3` gives the GA's strong corner (`summary-g-0.08-s-0.3.md`).
- **Run time.** About 5 seconds on the laptop.
- **Output.** `D/report.json`, `D/digest.json` (`ames.kernel-digest/1`, for the discovery hub) and `D/summary.md`.
