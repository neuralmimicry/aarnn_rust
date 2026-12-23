# NMDA voltage gate on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_nmda_gate.rs`, which reuses the synaptic-filter simulator. Three inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`); `FilterBilinear` low-pass sections on their own down to a 62.7 Hz CAB clock (tau up to 4.07 s, 9 Dec 2026); and the integrator leak bound (2 ± 2 Cout units × Hz). The TransferFunction (LUT) and Multiplier CAMs, the converters and phase-locked host writes are ASSUMED. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

The NMDA receptor is the synapse's coincidence detector. Its channel is blocked by Mg2+ at rest and opens when the membrane is depolarised while glutamate is bound. That makes it central to dendritic plateaus, NMDA spikes and Hebbian plasticity. This harness asks two questions.

- **Engine form.** Can the AN231E04 carry the engine's NMDA voltage gate closely enough to pass the functional and biological verdicts on held-out inputs? Where should the gate sit: on the host, in the chip's lookup table with a multiplier, as a clipped-linear stage, or as a comparator? What does each cost per chip?
- **Biological form.** How far is the engine's gate from the Mg2+ block of real neurons, and can the chip carry the biological form, which the engine simplifies?

The engine kernel is not changed here. The biological form is a PROPOSED engine-fidelity item for the user to decide.

## The kernel

`aarnn::dynamics::apply_synaptic_filter` (`src/aarnn/dynamics.rs:183`) updates three first-order branches per site. The NMDA branch takes a fraction of the rectified excitatory input, scaled by a sigmoid of the membrane potential at that step (`src/aarnn/dynamics.rs:201-212`):

```text
gate    = 1 / (1 + exp(-s (V + 40)))          (s > 0; s = 0 disables the gate)
nmda   <- nmda d_nmda + max(raw, 0) r_nmda gate
out     = (ampa + nmda - gaba) gain
```

| Item | Where |
|---|---|
| kernel | `aarnn::dynamics::apply_synaptic_filter`, `src/aarnn/dynamics.rs:183` |
| gate | `src/aarnn/dynamics.rs:201-206`, midpoint fixed at -40 mV |
| membrane potential passed | the layer's membrane potential `self.v_h[layer]` (`src/runner.rs:15032`) |
| sensitivity `s` | `NetworkConfig::aarnn_nmda_voltage_sensitivity`: 0 by default (gate off); 0.04 in the human biomimicry profile (`src/config.rs:2022`); C. elegans 0.02, Drosophila 0.03, hexapod 0.028, zebrafish 0.025 (`src/config.rs:2233-2461`) |
| GA range | 0.01-0.15 (`src/ga.rs:5220`, mutation at 5711) |
| NMDA time constant | 100 ms (`src/config.rs:521`) |

The reference is the engine function itself: the harness calls `apply_synaptic_filter` and takes its NMDA state, and a test checks it against the recurrence step by step.

## The biology

In a neuron the Mg2+ block acts on the channel, not on the transmitter. Jahr and Stevens (1990) give the unblocked fraction as

```text
B(V) = 1 / (1 + [Mg2+] / 3.57 mM exp(-0.062 V))          [Mg2+] = 1 mM
I    = g(t) B(V(t)) (E - V(t))                            E = 0 mV
```

The conductance `g(t)` follows the transmitter, and the block multiplies it at every instant, with the driving force toward the receptor's reversal potential. The harness's biological reference keeps everything else equal to the engine: `g` takes the engine's ungated deposits and decays with the engine's NMDA time constant. The current is expressed relative to its peak per unit conductance (at about -27 mV), so that 1 means the same thing as the engine's open gate. NMDA's rise time (a few ms) is not modelled in either.

This differs from the engine in three ways:

1. **Where the gate is centred.** The engine's sigmoid is centred at -40 mV. Half the receptors are unblocked at -20.5 mV in the biology, and its slope is 0.062 per mV against the engine's 0.04 (the GA range includes 0.062, but the midpoint is fixed).
2. **No driving force.** The engine's drive rises monotonically to 1 with depolarisation. The biological current peaks near -27 mV and falls to zero at the reversal potential. Below the peak the I-V curve has the negative slope that makes NMDA spikes and plateaus regenerative; above it the falling drive gives the plateau its stable upper level.
3. **When the gate acts.** The engine gates each deposit once, at the step it arrives. A depolarisation after the spike does nothing to it. In the biology the block acts throughout the conductance's decay, so glutamate bound 25 ms before a depolarisation still carries current. The coincidence window is therefore different in width and in symmetry.

## Circuits

Every design holds the NMDA state in one first-order `FilterBilinear` low-pass section fed by host writes, as the synaptic filter's NMDA branch does (see [kernel-synaptic-filter.md](kernel-synaptic-filter.md)). The same rules carry over: the clock lattice (from one tick every 15 steps to 64 ticks per step), the pole limit, the measured leak and external converters. The designs differ in where the voltage dependence is applied.

| Class | Form | Section holds | Voltage dependence | Chip resources per instance | Per chip |
|---|---|---|---|---|---|
| host-gate | engine | the gated NMDA state | the host scales each deposit by the engine's gate before the DAC | 1 op-amp, 2 I/O cells | 3 (I/O cells) |
| lut-gate | engine | the gated NMDA state | the membrane potential enters through a second DAC; a TransferFunction (8-bit SAR + the chip's LUT) gives the gate; a Multiplier scales the deposit | 3 op-amps, 1 comparator, 2 SARs, the LUT, 3 I/O cells | 1 (the chip's one LUT) |
| pwl-gate | engine | the gated NMDA state | a clipped line through 0.5 at -40 mV, slope fitted minimax to the sigmoid, then a Multiplier | 3 op-amps, 1 comparator, 1 SAR, 3 I/O cells | 2 (op-amps) |
| comparator-gate | engine | the gated NMDA state | a comparator at -40 mV switches the deposit on or off | 2 op-amps, 1 comparator, 3 I/O cells | 2 (I/O cells) |
| ungated | reduced | the ungated state | none: the reduced kernel | 1 op-amp, 2 I/O cells | 3 (I/O cells) |
| bio/host | biology | the ungated NMDA conductance | the host multiplies its read by `B(V) (E - V)` at the membrane potential it holds | 1 op-amp, 2 I/O cells | 3 (I/O cells) |
| bio/lut | biology | the ungated NMDA conductance | `B(V) (E - V)` in the LUT on the membrane potential; a Multiplier on the section's output | 3 op-amps, 1 comparator, 2 SARs, the LUT, 3 I/O cells | 1 (the chip's one LUT) |

Notes on the chip-side stages:

- **Not decoded.** The TransferFunction and Multiplier CAMs are not yet decoded on the Pi.Ka. Both are modelled as an 8-bit SAR on one operand with a capacitor-ratio gain (0.1 % mismatch) and an auto-nulled offset. Their accuracy beyond that is ASSUMED. The gate stage is assumed to run on a fast CAB clock, so its conversion delay (tens of µs) is ignored.
- **The membrane potential comes from the host here.** An on-chip gate pays only when the membrane is on the same chip. With the membrane on the host, the chip-side classes spend an extra input cell and op-amps (and, for the LUT designs, the chip's only LUT and two SARs) to compute what the host already can.
- **Two-point baseline (bio/lut).** On the output side the section's offset passes through the table, so it reads as a small tonic current that depends on the membrane potential. A single startup read cannot remove it. The host takes two startup reads with no input, at the table's largest and smallest entries, and then predicts the baseline from the table's nominal value at the membrane potential it writes. `bio/lut/16-bit/synced/one-point` is the ablation.

Class names add the converters (`/16-bit`, `/12-bit`) and `/synced` when the host writes are phase-locked to the CAB clocks (ASSUMED) or `/free` when they are not.

## Method

The method follows the synaptic filter's, the active dendrite's, the adaptive threshold's and short-term plasticity's.

- **Suites.** The training and held-out suites use disjoint seed namespaces and different membrane-potential courses; the tests check that both are deterministic. Afferent input is Poisson (40 excitatory, 12 inhibitory afferents, as in the synaptic filter).
  - **Training:** membrane steps through -80, -60, -40, -20 and 0 mV (300 ms each, 3 s); an Ornstein-Uhlenbeck membrane around -60 mV; dendritic plateaus from -70 mV to -35..-15 mV, 100-300 ms long; isolated probes at -60 and -30 mV.
  - **Held-out:** steps through -70, -50, -30 and -10 mV; a 2 s ramp between -85 and 0 mV; plateaus to -30..-10 mV; an Ornstein-Uhlenbeck membrane around -45 mV; isolated probes at -75, -45 and -25 mV; a gate sweep (3 probes at each of -80 to 0 mV in 10 mV steps); and the coincidence protocol.
  - **Coincidence protocol:** a probe at t0 and a 50 ms depolarisation from -70 to -20 mV (2 ms rise, 5 ms fall) starting at t0 + delta, for delta from -100 to +100 ms, twice each. A 50 ms depolarisation stands for a short dendritic plateau or a burst of back-propagating action potentials.
- **Device.** Each design is simulated clock by clock, with capacitor-ratio mismatch (0.1 %, 1 sigma), auto-nulled op-amp offsets, comparator offsets, noise, the measured integrator leak drawn per section, host write latency (measured) and jitter (20 µs, ASSUMED), converter quantisation, the 8-bit SAR and LUT quantisation, and clipping at the rails.
- **Tuning.** Every clock on the lattice and every headroom (1.5, 3, 6) on the training suite only, against the class's own target. The score is the worst metric-to-threshold ratio over 8 device instances from the training seed namespace. A design with a hardware-rule violation scores worse than any realisable one, and a design that fails the functional verdict ranks after every one that passes (`FUNCTIONAL_FAIL_RANK`).
- **Verdicts.** Held-out, over 8 other device instances. Each design is scored against its own target (the engine for engine-form classes, the biology for bio classes) and, from the same simulations, against the biology. All thresholds are PROPOSED.
  - **Functional:** the per-step NMDA current, RMS error over the target's range on each stimulus (floored at a tenth of the open-gate probe peak, as the STP harness floors its range), worst stimulus, at most 5 %.
  - **Biological:**

    | Check | Measure | Threshold |
    |---|---|---|
    | Charge | isolated probes, charge over the kernel window, relative | 5 % |
    | Shape | isolated probes, RMS over the target kernel's peak | 5 % |
    | tau | isolated probes, fitted decay, each system against its own fit | 5 % |
    | Gate curve | gate sweep, mean charge per level, error over the open-gate charge | 0.05 |
    | Coincidence | coincidence protocol, mean charge per delta, error over the open-gate charge | 0.05 |

    Charge, shape and tau are scored only on probe kernels at least a tenth of the open-gate kernel. At s = 0.15 the engine's gate leaves 0.5 % of the kernel at -75 mV. That is below what any readout can measure relative to itself and below what matters to the network, and the gate sweep scores it in open-gate units instead.

## Findings

All findings are SIMULATED unless marked otherwise.

### 1. The engine's gate fits on the chip at 16 bits; the host is the cheap place for it

| Design | s = 0.01 | s = 0.04 (default) | s = 0.15 | Per chip |
|---|---|---|---|---|
| host-gate/16-bit/synced | 8/8, 8/8 (0.34) | 8/8, 8/8 (0.72) | 8/8, 8/8 (0.36) | 3 |
| host-gate/12-bit/synced | 8/8, 7/8 (1.33) | 8/8, 4/8 (2.61) | 5/8, 6/8 (1.42) | 3 |
| host-gate/12-bit/free | 4/8, 5/8 (4.79) | 5/8, 2/8 (3.93) | 3/8, 4/8 (5.25) | 3 |
| lut-gate/16-bit/synced | 8/8, 8/8 (0.43) | 8/8, 8/8 (0.42) | 8/8, 8/8 (0.50) | 1 |
| lut-gate/12-bit/synced | 8/8, 5/8 (1.52) | 8/8, 2/8 (2.58) | 0/8, 0/8 (6.70) | 1 |
| pwl-gate/16-bit/synced | 8/8, 8/8 (0.38) | 8/8, 8/8 (0.83) | 0/8, 0/8 (13.99) | 2 |
| comparator-gate/16-bit/synced | 0/8, 0/8 | 0/8, 0/8 | 0/8, 0/8 | 2 |
| ungated/16-bit/synced | 0/8, 0/8 (28.5) | 0/8, 0/8 (81.4) | 0/8, 0/8 (57.1) | 3 |

Each cell gives functional and biological passes over 8 held-out instances, with the worst metric-to-threshold ratio in brackets (below 1 passes both).

- **host-gate at 16 bits passes across the GA's range.** It costs the chip nothing beyond the section: the host already holds the membrane potential.
- **lut-gate passes too, at one per chip.** It needs the chip's only LUT and two of its four SARs. It is worth it only when the membrane potential is on the same chip.
- **The clipped line fails at steep gates.** Its best-fit transfer error is 0.004 at s = 0.01, 0.023 at 0.04 and 0.060 at 0.15. At 0.15 the held-out gate error is 0.083, above the 0.05 threshold. Only the LUT follows the GA's steep corner.
- **The comparator and the ungated kernel fail everywhere.** A binary gate errs by 0.5 at the midpoint. The reduced kernel's gate error is 0.59 to 0.99 of the open-gate charge.
- **Free-running writes fail.** A 2 kHz section clock against jittered writes misses or doubles deposits (coincidence error up to 0.26).
- **A decimated on-chip gate is wrong.** When no clock passes, the tuner falls back to a section that ticks once every few steps (lut-gate/12-bit at 500 Hz and pwl-gate at 125 Hz, both at s = 0.15). Such a section gates the sum of several deposits at the membrane potential of the tick, not of each deposit's own step. Its coincidence error is 0.34 (lut-gate) and 0.70 (pwl-gate). An on-chip gate must tick at least once per engine step.

### 2. Gating before the section costs two bits; gating after it does not

At the default NMDA time constant (100 ms), the engine-form designs fail the charge and tau checks at 12 bits (12-13 % at s = 0.04). bio/host fails nothing at 12 bits (worst ratio 0.53). At 300 ms every design needs more than 12 bits (finding 5). The two designs share the section, its codes (2 kHz, Cin 7, Cint 200, Cout 1) and the converters. The only difference is where the voltage dependence acts:

- **host-gate and lut-gate scale the deposit before the section.** At -70 mV the engine's gate shrinks the kernel to 0.23 of the open kernel at s = 0.04 and to 0.011 at s = 0.15, so the readout resolves the resting kernel with two or more fewer bits.
- **bio/host keeps the full conductance in the section.** The voltage dependence acts after the readout, on the host, so the ADC always sees the whole kernel.
- **bio/lut puts it after the section but before the ADC.** At 12 bits it fails for the same reason as host-gate (1/8 biological, charge 13 %).

### 3. The chip carries the biological form

| Design | Functional | Biological | Worst ratio | NRMSE max | Gate | Coincidence | Per chip |
|---|---|---|---|---|---|---|---|
| bio/host/16-bit/synced | 8/8 | 8/8 | 0.21 | 1.03 % | 0.008 | 0.004 | 3 |
| bio/host/12-bit/synced | 8/8 | 8/8 | 0.53 | 1.24 % | 0.026 | 0.009 | 3 |
| bio/lut/16-bit/synced | 8/8 | 8/8 | 0.26 | 1.04 % | 0.013 | 0.008 | 1 |
| bio/lut/12-bit/synced | 8/8 | 1/8 | 2.65 | 2.79 % | 0.027 | 0.024 | 1 |
| bio/lut/16-bit/synced/one-point | 8/8 | 2/8 | 3.14 | 2.68 % | 0.157 | 0.057 | 1 |

These are scored against the Mg2+-block biology. They do not depend on the engine's sensitivity.

- **The biology costs the chip no more than the engine's form.** bio/host packs three per chip like host-gate. At 100 ms it passes at 12 bits where host-gate needs 16.
- **bio/lut needs the two-point baseline.** With one startup read, the section's offset seen through `B(V) (E - V)` leaves a voltage-dependent tonic current: gate error 0.157 instead of 0.013.
- **One LUT serves a whole compartment, not one synapse.** B(V) depends only on the local membrane potential, so every NMDA synapse onto one compartment can sum its conductance first (linear) and share one table and one multiplier. The one-per-chip limit is per compartment.

### 4. The engine's gate is far from the Mg2+ block (references only)

| Measure | s = 0.01 | s = 0.04 | s = 0.15 |
|---|---|---|---|
| Largest gate difference over -80..0 mV (at 0 mV) | 0.599 | 0.832 | 0.998 |
| Charge with a depolarisation 25 ms after the spike, over rest: engine / biology | 1.00 / 1.71 | 1.00 / 1.71 | 1.00 / 1.71 |
| Charge with a depolarisation 25 ms before the spike, over rest: engine / biology | 1.29 / 1.57 | 2.98 / 1.57 | 86.7 / 1.57 |
| Asymmetry of the extra charge, (after - before) / total: engine / biology | -1.00 / +0.24 | -1.00 / +0.24 | -1.00 / +0.24 |
| Largest coincidence difference (open-gate charge) | 0.238 | 0.379 | 0.641 |
| Engine against biology, NRMSE on the held-out drive stimuli | 20.9-24.9 % | 20.9-27.2 % | 24.7-34.5 % |

The coincidence curve at the default (charge over the open-gate charge):

| delta (ms) | -100 | -75 | -50 | -40 | -25 | -10 | 0 | 10 | 25 | 50 | 75 | 100 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Engine | 0.231 | 0.231 | 0.690 | 0.690 | 0.690 | 0.690 | 0.231 | 0.231 | 0.231 | 0.231 | 0.231 | 0.231 |
| Biology | 0.288 | 0.288 | 0.311 | 0.371 | 0.450 | 0.519 | 0.550 | 0.525 | 0.492 | 0.447 | 0.412 | 0.384 |

What this means:

- **The engine's coincidence window has the wrong order.** In the engine only a depolarisation already present when the input arrives raises the NMDA charge (asymmetry -1.00). In the biology the largest charge comes when the input arrives at the depolarisation's onset, and an input 25-100 ms before the depolarisation still gains 33-71 %. That is the causal order (input, then back-propagating spike or plateau) that NMDA-dependent Hebbian plasticity relies on. In the engine that order gains nothing.
- **Simultaneous coincidence is missed.** At delta = 0 the depolarisation has not risen when the deposit is gated, so the engine gives the resting charge (0.231). The biology gives its peak (0.550).
- **The engine has no reversal.** Its drive keeps rising to 0.83 at 0 mV (0.998 at s = 0.15), where the biological current is zero. In the engine, NMDA does not set an upper level for a plateau.
- **A steeper gate makes the box sharper, not more biological.** At s = 0.15 a depolarisation before the spike multiplies the charge 87-fold and one after it still adds nothing.

### 5. At the GA's slowest NMDA time constant, the gate must act after the section

The GA samples the NMDA time constant from 10 to 300 ms (`src/ga.rs:5276`). At 300 ms (s = 0.04) the pole limit forces every design onto a decimated section: 500 Hz, one tick every 2 steps (SYS 64, CAB divider 500; Cin 9, Cint 150, Cout 1; step decay 0.996672 / 0.996670).

| Design | Functional | Biological | Worst ratio | Charge | tau | Gate | Coincidence | Per chip |
|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | 8/8 | 8/8 | 0.99 | 2.74 % | 4.95 % | 0.010 | 0.010 | 3 |
| host-gate/12-bit/synced | 3/8 | 0/8 | 11.15 | 19.69 % | 55.73 % | 0.058 | 0.051 | 3 |
| lut-gate/16-bit/synced | 8/8 | 0/8 | 4.48 | 2.81 % | 4.71 % | 0.014 | 0.224 | 1 |
| pwl-gate/16-bit/synced | 0/8 | 0/8 | 8.88 | 4.92 % | 2.83 % | 0.024 | 0.444 | 2 |
| bio/host/16-bit/synced | 8/8 | 8/8 | 0.58 | 0.97 % | 1.28 % | 0.009 | 0.008 | 3 |
| bio/host/12-bit/synced | 8/8 | 5/8 | 1.25 | 6.27 % | 5.15 % | 0.058 | 0.022 | 3 |
| bio/lut/16-bit/synced | 8/8 | 8/8 | 0.58 | 0.93 % | 1.21 % | 0.012 | 0.011 | 1 |
| bio/lut/16-bit/synced/one-point | 4/8 | 0/8 | 9.80 | 0.93 % | 1.21 % | 0.490 | 0.162 | 1 |

- **Gates after the section survive decimation.** bio/host and bio/lut apply the block to each step's read, so a section that ticks every second step does not matter to them. Both pass at 16 bits with margin (0.58).
- **On-chip gates before the section do not.** lut-gate gates the two-step sum at one membrane potential and fails the coincidence check (0.224). This is finding 1's decimation failure at the default sensitivity.
- **host-gate passes with no margin.** The host gates each deposit before it sums the block, so the order is right, but the tau error is 4.95 % against 5 %.
- **12 bits fail for every design.** bio/host/12 fails on charge (6.3 %) and the gate curve (0.058). This matches the synaptic filter's finding that slow kernels need an ADC of at least 14 bits. A 14-bit class was not run here.
- **The two-point baseline matters more.** With one startup read, bio/lut's gate error rises to 0.490.
- **The divergence from the biology stays.** A depolarisation 25 ms after the spike gives x1.00 in the engine and x1.33 in the biology. One 25 ms before gives x2.98 and x1.21. The largest coincidence difference is 0.394, and the engine against the biology is 23.4-28.4 % NRMSE on the drive stimuli.

## Recommended designs

**For the engine as it stands: `host-gate/16-bit/synced`.** The host gates each deposit; the chip holds the NMDA section. It passes at every sensitivity in the GA's range and at 300 ms, with no margin there.

| Item | NMDA tau 100 ms (default) | NMDA tau 300 ms |
|---|---|---|
| Section clock | 2 kHz (SYS 16, CAB divider 500; 2 ticks per step) | 500 Hz (SYS 64, CAB divider 500; 1 tick every 2 steps) |
| Codes | Cin 7, Cint 200, Cout 1 | Cin 9, Cint 150, Cout 1 |
| Step decay (engine / codes) | 0.990050 / 0.990065 | 0.996672 / 0.996670 |
| Headroom | 1.5 times the training range | 1.5 times the training range |
| Converters | 16-bit DAC and ADC (ASSUMED external), host writes phase-locked to the CAB clock (ASSUMED) | the same |
| Per chip | 3 (analogue I/O cells) | 3 (analogue I/O cells) |

**For the biology (PROPOSED, the user's decision): `bio/host/16-bit/synced`.** The chip holds the ungated NMDA conductance with the same codes and clocks as above. The host multiplies each read by `B(V) (E - V)` relative to its peak. It passes 8/8 and 8/8 against the Mg2+ block at 100 ms (worst ratio 0.21) and at 300 ms (0.58), three per chip. With 12-bit converters it passes at 100 ms (0.53) but not at 300 ms (5/8). When a membrane runs on the same chip, `bio/lut/16-bit/synced` with the two-point baseline puts the block in the LUT, one compartment per chip, and passes at both time constants.

## Proposed engine-fidelity item (for the user to decide)

The engine kernel is unchanged. The proposal is to replace the input-side sigmoid with the conductance form in `apply_synaptic_filter`:

```text
nmda  <- nmda d_nmda + max(raw, 0) r_nmda              (ungated conductance)
I_nmda = nmda B(V) (E_nmda - V) / max_V[B(V) (E_nmda - V)]
B(V)   = 1 / (1 + [Mg2+] / 3.57 exp(-0.062 V))
```

- **What it restores.** The causal coincidence window, the reversal potential, and the negative-slope I-V region that makes NMDA spikes and plateaus regenerative and self-limiting. These are substrates for the dendritic computation and Hebbian timing that the AARNN aims to let emerge.
- **What it costs.** On the AN231E04 nothing extra: bio/host packs three per chip like host-gate, with the same converters or fewer, and keeps its margin on a decimated section. On the CPU it is one exponential per site per step, as now.
- **What it changes.** The NMDA drive no longer rises monotonically with depolarisation. It peaks near -27 mV, falls to zero at 0 mV and reverses sign above it. The ratio of NMDA to AMPA charge at rest moves (0.288 against 0.231 of the open charge at -70 mV at s = 0.04). Existing tuned networks would need retuning. `[Mg2+]` could become a parameter (and a neuromodulatory handle) instead of the sensitivity.
- **Not covered.** NMDA's rise time (several ms), GluN2 subunit kinetics and temperature dependence. Each would be a further section or parameter.

## Open items

- **Hardware.** Nothing here was programmed. The TransferFunction and Multiplier CAMs need decoding on the Pi.Ka before lut-gate or bio/lut can be tried, and the Pi.Ka has no ADC path: every design needs external converters. Any hardware window must keep at most one decoded byte off design at a time.
- **On-chip membrane.** The chip-side gates pay only with the membrane on the same chip; no bio-faithful on-chip membrane design exists yet (see [gap-assessment.md](gap-assessment.md)).
- **Time constants.** Only 100 ms (default) and 300 ms (the GA's top, at s = 0.04) were run. 14-bit converters, the fast end of the range (10 ms) and the sensitivity corners at 300 ms were not.
- **Metric definitions.** The kernel floor (a tenth of the open-gate kernel) and every threshold are PROPOSED.
- **Biology reference.** Jahr and Stevens (1990) with 1 mM Mg2+. Other published fits differ in the half-block point and slope, and [Mg2+] and temperature differ between preparations. The verdicts against the biology hold only for this fit.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel nmda-gate --out D [--sensitivity 0.04] [--tau-ms 100]
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8). The summaries in [results/nmda-gate-2026-12-09](results/nmda-gate-2026-12-09/) reproduce byte for byte.
- **Corners.** `--sensitivity 0.01` and `--sensitivity 0.15` give the GA's sensitivity corners (`summary-s-0.01.md`, `summary-s-0.15.md`); `--tau-ms 300` gives the slow NMDA run (`summary-tau-300.md`).
- **Run time.** A few seconds per run on 16 threads.
- **Output.** `D/report.json` and `D/summary.md`.
