# Subthreshold floating-gate FPAA circuits for the AARNN kernels

> **Hardware status: SIMULATED.** No FPAA, floating-gate or discrete subthreshold circuit was built, programmed or measured for this study. The device is the Georgia Tech RASP 3.0 SoC FPAA, modelled from its papers (`crates/aarnn-ames/src/fpaa_subthreshold.rs`). Every number carries a status: `verified` (read in the cited paper), `secondary`, `derived` (arithmetic on cited numbers) or `assumed` (a placeholder for measurement). The simulator is `crates/aarnn-ames/src/subthreshold_simulator.rs`; the harnesses are `kernel_subthreshold.rs` and `kernel_subthreshold_soma.rs`. All metrics and thresholds are PROPOSED. This is not a provenance record.

## Question

The AN231E04 studies (see [kernel-synaptic-filter.md](kernel-synaptic-filter.md) and the other kernel pages) put every AARNN kernel on a switched-capacitor FPAA. Subthreshold (weak-inversion) analogue circuits are the other common way to build neuromorphic hardware. This page asks, kernel by kernel:

- can a subthreshold floating-gate (FG) FPAA hold the same kernels, judged by the same functional and biological verdicts on held-out chips;
- what it costs in fabric, power, time scale, temperature sensitivity and calibration;
- which kernels gain from it, and which do not;
- what hardware the estate could use to check it.

## What "subthreshold" means on each kind of FPAA

**On the AN231E04 (switched capacitor).** The AN231E04 is built from op-amps and comparators that run above threshold, clocked through capacitor banks by non-overlapping phases. Its configurable analogue modules (CAMs) are defined by capacitor ratios (8-bit codes) and a clock taken from a lattice of even dividers. The user has no access to any transistor's bias point. So no circuit on it runs in weak inversion. "A subthreshold circuit" on the AN231E04 can only mean an *emulation*: the exponential, sigmoid or Boltzmann curve is drawn by the 8-bit look-up-table CAM or a piecewise-linear chain, and every time constant is set by a clock and a capacitor ratio, not by a bias current. That reproduces the function at 8 bits. It brings none of weak inversion's physical properties: no native exponential, no continuous time, no pA-level power. In exchange, SC time constants depend on ratios and the clock, so they barely move with temperature, and the measured leak (2 ± 2 Cout units × Hz) is the only drift term.

**On a floating-gate FPAA (true weak inversion).** On the RASP 3.0 every bias is a floating-gate pFET programmed to a current between about 10 pA and 100 nA. In that range a transistor's drain current is exponential in its gate voltage, `I = I0 exp(kappa V_g / U_T)`. The circuits run in continuous time and in current mode:

- the **DPI** (differential-pair integrator) is a first-order low-pass with `tau = C U_T / (kappa I_tau)`, whose gain is a current ratio;
- a **differential pair** gives a Boltzmann sigmoid, `I_out / I_tail = 1 / (1 + exp(-kappa (V - V_half) / U_T))`, with no table;
- **translinear loops** multiply and divide currents (`I1 I2 / I3`);
- currents **sum** on a wire (Kirchhoff).

These are the functions the AARNN kernels are made of: exponential decays, Boltzmann gates (NMDA Mg block, Hodgkin–Huxley steady states), and products (STP release `u x`, conductance times driving force). The costs are physical: `U_T = kT/q` moves every slope and time constant with temperature; transistor mismatch must be absorbed by FG programming or calibration; and pA leakage sets a floor on the current, so a 1 pF capacitor holds at most a few milliseconds. Biological seconds need either a large off-chip capacitor or a sped-up time scale.

## Short answer

- **In real time, the synaptic filter passes both verdicts on a subthreshold FG FPAA, and STP comes within one instance.** Both run at biological time on off-chip 100 pF capacitors, are calibrated per chip, and are read by a 12-bit ramp ADC each step. The synaptic filter passes 8/8 and 8/8 (worst ratio 0.59) and STP 7/8 and 8/8. The NMDA gate (engine form) passes the functional verdict 8/8 and the biological 6/8; the adaptive threshold 8/8 and 4/8. Running sped up, with on-chip 1 pF capacitors, fails the time-constant metrics, except for the active dendrite: at 100x it passes the biological verdict on 8/8 in 177 nW and the functional verdict on 6/8 (worst ratio 1.04).
- **The binding limit is not the one that binds the AN231E04.** On the AN231E04 it is 8-bit capacitor codes, I/O cells and converter resolution. On the FG FPAA it is:
  - kT/C noise on a 1 pF node, which swamps the small probes the tau metrics read once a pedestal linearises the DPI;
  - leakage and the 10 pA programming floor, which cap a 1 pF time constant at 3.7 ms, so biological seconds need off-chip capacitors (one pin each) or a speed-up;
  - temperature. FG current ratios drift as `R^(T0/T)`. With no compensation, or with the FG bootstrap reference alone, every design fails at ±10 K; only temperature-indexed re-targeting passes.
- **The soma does not pass even on an ideal chip.** The native "thermodynamic" gate (a differential-pair Boltzmann with a two-exponential tau) is a different model from the Pospischil Hodgkin–Huxley rates. Its h time constant is off by up to a factor of 2.5 and n's steady state by 0.048, and the F-I curve then misses by up to 80 %. Native channel circuits need richer rate forms before the soma can be judged on the chip.
- **The AN231E04 stays the deployed FPAA.** It passes every kernel it was tried on, and its switched-capacitor time constants hold over temperature. Subthreshold FG is the better match for biomimicry (native exponentials, sigmoids and products, nW–µW per kernel), but this study gives no reason to buy hardware yet. The cheapest real check is a discrete breadboard (see Hardware options).

## Device model

`RaspSubthreshold` implements `FpaaDevice` (`--device rasp-subthreshold`; `ames --device rasp-subthreshold device` prints all 35 facts with their sources). The figures that drive the results:

| Item | Value | Status | Source |
|---|---|---|---|
| Fabric | 350 nm, 98 CABs, 98 CLBs, ~600,000 FG parameters, open-core MSP430 at 20–25 MHz | verified | GEORGE16, WOSET20 |
| CAB contents | OTAs, FG-input OTAs, nFET/pFET, capacitors; AMES uses 3 OTAs, 6 transistors, 4 × 0.5 pF per CAB | types verified, counts assumed | GEORGE16, NAT18 |
| Signal DACs | 16, 7-bit | verified | GEORGE16 |
| Ramp ADC | 12-bit, 1 CAB + 4 CLBs per channel, 45 mV offset; 110 µs per 12-bit conversion | verified; rate derived | GEORGE16, KIM16 |
| FG programming | < 1 % for subthreshold currents; AMES uses 0.5 % (1 sigma) at or above 10 pA, growing as `sqrt(10 pA / I)` below | derived | GEORGE16, KIM16 |
| Kernel calibration residual | 0.3 % per measured tau or gain | assumed | from KIM16's 14-bit averaged measurement |
| Weak-inversion range | 10 pA to 100 nA | assumed | KIM16 (lower end) |
| Time constant on one capacitor | `tau = C U_T / (kappa I)`: 3.69 ms at 1 pF and 10 pA | derived | CHICCA14 |
| Log-domain noise | `sqrt(kappa q / (C U_T))`: 0.21 % at 1 pF, 0.021 % at 100 pF | derived | kT/C on the node |
| Temperature, DAC bias | 840 Hz Gm-C filter moved 2 kHz over 60 °C: 2.03 %/K | derived | SHAH18 Fig. 4 (measured) |
| Temperature, FG bootstrap reference | same filter moved 76 Hz: 0.15 %/K | derived | SHAH18 Fig. 4 (measured) |
| Temperature, current ratios | a programmed ratio R drifts as `R^(T0/T)` | verified | SHAH18 |
| Temperature, sigmoid slope | `kappa / U_T` falls as 1/T (−0.33 %/K) unless the input scale is PTAT | derived | `U_T = kT/q` |
| Leakage | 1 fA per node, doubling every 8 K; 1 pA per pad for an off-chip capacitor | assumed | placeholders |
| kappa, capacitor and translinear spreads, flicker | 0.7 (2 % chip, 1 % device); capacitors 5 % absolute, 0.5 % local; translinear 1 %; flicker gain 0.3 % | assumed | placeholders |
| Power | OTA 10 nA; ADC 10 µW per channel; DAC 5 µW; processor 10 mW when it runs a step loop | assumed | placeholders |
| Pins | 24 analogue, 32 digital | assumed | pin-out not found |

Sources (full references in `fpaa_subthreshold.rs`): GEORGE16 (George et al., IEEE TVLSI 24(6), 2016); KIM16 (Kim, Hasler, George, IEEE TVLSI 2016); SHAH18 (Shah et al., IEEE TVLSI 26(3), 2018); NAT18 (Natarajan, Hasler, IEEE TBioCAS 12(4), 2018); WOSET20; CICC22; CHICCA14 (Proc. IEEE 102(9), 2014); BI07 (Neural Comput. 19(10), 2007).

## Simulator and circuits

`subthreshold_simulator.rs` builds every kernel from eight primitives (`SubthresholdPrimitive` in `circuit_ir.rs`): DPI, differential-pair sigmoid, wide-range OTA, translinear multiplier, translinear normaliser, current mirror, capacitor and comparator.

- **DPI.** The full equation `tau (1 + I_th / I) dI/dt + I = I_th I_in / I_tau − I_th` is solved exactly over each step, by separation of variables and a safeguarded Newton step, so large inputs cost no extra sub-steps. A test checks it against fine Euler integration.
  - A *classic* DPI has no pedestal and is log-domain nonlinear at small currents.
  - A *pedestal* DPI sits on a constant input current (30, 100 or 300 times `I_tau`), around which it is linear. Its readout subtracts the realised rest current. On an ideal chip it tracks the engine's exponential filter to 0.5 %.
- **Inputs.** Inputs come from the 7-bit DACs, or from PWM at 20 MHz when that is finer. They are held per step, matched to the engine's `x = d x + dep` at the step boundaries. Spikes are charge pulses.
- **Chip instances.** Each instance draws its FG programming errors, kappa, capacitors, offsets, leakage and flicker from its seed. Calibrated classes replace the programming errors on each measured tau and gain with the 0.3 % residual.
- **Temperature.** All the temperature terms above, in three modes:
  - *none* (DAC or fixed-charge biases);
  - *global* (the FG bootstrap PTAT reference, which fixes absolute currents but not ratios or slopes);
  - *full* (biases re-targeted at each temperature, 0.2 % residual per 10 K, assumed).
- **Operating point.**
  - *Accelerated* classes use 1 pF on chip, with the speed-up rounded up to 50, 100, 500 or 1000 times biology so that the slowest tau fits above the 10 pA floor. Their outputs stay on chip.
  - *Real-time* classes put each time constant on a 100 pF off-chip capacitor (one pin each), and the host reads the output every 1 ms step through a 12-bit ramp ADC.
  - A design whose largest current leaves weak inversion (above 100 nA) is only chosen when its class has nothing else, and it is flagged.

| Kernel | Circuit |
|---|---|
| Synaptic filter | three DPIs (AMPA 5 ms, NMDA 100 ms, GABA 10 ms), currents summed on a wire, NMDA gated by a differential pair |
| NMDA gate, engine | differential-pair gate into one DPI |
| NMDA gate, biology | conductance DPI; Jahr–Stevens Mg2+ block as a differential pair (a Boltzmann in V, as the biology is); driving force `E − V` by a wide-range OTA |
| Active dendrite | calcium and plateau DPIs; trigger by a rectifying mirror and translinear normaliser `over / (1 + over)`; boost by a translinear product; 4 sub-steps per step |
| Adaptive threshold | offset and rate as pedestal DPIs (the offset signed around its pedestal), spikes as charge pulses, the clamp as a node limiter; the Izhikevich neuron runs on the host in closed loop |
| STP | the deficits `u − U` and `1 − x` as pedestal DPIs, release `u x` by a translinear product, jumps as charge pulses |
| Soma (new) | Pospischil RS Hodgkin–Huxley cell; each gate as a differential-pair Boltzmann steady state with `1/tau = a e^{b(V−c)} + d e^{−e(V−c)} + g` (two subthreshold exponentials), `m^3 h` and `n^4` by translinear loops, driving forces by wide-range OTAs |

The soma's reference is a Hodgkin–Huxley integration (RK4 at 0.01 ms, current held per 1 ms step). Its PROPOSED metrics are:

- spike coincidence ≥ 0.8 within ±2 ms on 3 s of OU noise current;
- F-I within 5 % (biological) or 10 % (functional) at 1.5, 2, 2.5 and 4 times rheobase;
- rheobase within 5 %;
- latency and first ISI within 1 ms + 5 %;
- adaptation within 0.05;
- spike half-width within 15 %.

## Method

The method is the same as for the AN231E04 kernels:

- the engine function is the reference;
- each class tunes its knobs (pedestal, headroom, OTA linear range) on 8 training instances;
- the verdicts come from 8 held-out instances in disjoint seed namespaces.

Functional and biological verdicts are separate and use the kernels' existing metric code (`metrics_with` in each `kernel_*.rs`, factored out with no change to its arithmetic). Each design is also scored on the ideal chip (the "design floor") and at ±10 K in the three temperature modes. All thresholds are the existing PROPOSED ones (5 % for most).

## Results (SIMULATED)

Full table and per-metric ratios: [results/subthreshold-2026-12-09/summary.md](results/subthreshold-2026-12-09/summary.md). The best class per kernel:

| Kernel | Best design | Functional | Biological | Worst ratio (binding) | Design floor | Per chip (binding) | Analogue power / kernel | ±10 K, full compensation (bio) |
|---|---|---|---|---|---|---|---|---|
| Synaptic filter | dpi-pedestal/cal/real-time/12-bit | 8/8 | 8/8 | 0.59 (charge) | 1.19 | 8 (analogue pins) | 15.5 µW | 8/8, 7/8 |
| NMDA gate, engine | engine/dpi-pedestal/cal/real-time/12-bit | 8/8 | 6/8 | 1.46 (charge) | 1.75 | 9 (processor I/O) | 15.1 µW | 7/8, 2/8 |
| NMDA gate, biology | bio/dpi-pedestal/cal/real-time/12-bit | 8/8 | 2/8 | 1.57 (charge) | 2.04 | 9 (processor I/O) | 15.1 µW | 5/8, 1/8 |
| Active dendrite | native/cal (100x, on chip) | 6/8 | 8/8 | 1.04 (nrmse) | 0.90 | 5 (processor I/O) | 177 nW | 8/8, 8/8 |
| Adaptive threshold | pedestal/cal/real-time/12-bit | 8/8 | 4/8 | 1.75 (closed-loop adaptation) | 0.25 | 9 (processor I/O) | 10.2 µW | 0/8, 0/8 |
| STP | deficit/cal/real-time/12-bit | 7/8 | 8/8 | 1.03 (nrmse) | 0.21 | 9 (processor I/O) | 10.1 µW | 1/8, 0/8 |
| Soma | thermo/cal (100x) | 0/8 | 0/8 | 17.0 (F-I) | 15.0 | 9 (CABs) | 1.9 µW | 0/8, 0/8 |

- **Power.** It counts the kernel's bias currents, OTAs and converters. The on-chip processor that streams the step loop adds an ASSUMED 10 mW per chip whatever the number of kernels.
- **Temperature.** With no compensation or with the bootstrap reference alone, every design fails at both −10 K and +10 K.
- **Design floors.** The floor is the design scored on an ideal chip: no mismatch, noise, leakage or temperature, but the same converters. On an accelerated class, a floor above 1.0 means the circuit form fails (the classic DPI, the soma).
- **Floors on real-time classes.** Some real-time classes score worse on the ideal chip than on real ones (synaptic filter 1.19 against 0.59). The likely reason is that the 7-bit inputs and the 12-bit readout quantise with no noise to dither them, so their errors add up in the charge metric. This is an inference, not isolated by a separate run.

## Findings

### 1. In real time on off-chip capacitors, the DPI kernels pass or come close

At biological time the synaptic filter passes both verdicts on every held-out chip, with three 100 pF capacitors (3 pins) and one 12-bit ADC channel. Its tau error is 0.00 of the threshold after calibration. STP passes the biological verdict 8/8 and the functional verdict 7/8 (release NRMSE 1.03 of the line). The NMDA gate in its engine form passes 8/8 and 6/8. The pedestal is what makes these work: it keeps the DPI linear, so its steady state equals the engine's to the programming accuracy.

### 2. Sped up on 1 pF, the tau metrics fail, and calibration does not help

At 50–1000 times biology on 1 pF, the tau metrics are 26 times their line for the synaptic filter, 29–31 for the NMDA gate, 48–55 for the homeostasis tau and 8–9 for the threshold-increment tau. Calibrated and open chips score alike (26.08 against 26.14), so mismatch is not the cause. On the ideal chip the same designs score 0.16–0.26. Moving to 100 pF, which divides the log-domain noise by ten, removes the failure (tau 0.00).

The only term that depends on the capacitor and survives calibration is the kT/C noise on the DPI node. Our inference is that it is the cause; it was not isolated by a separate noise-off run. With a pedestal of 30, the node rests at 29 times its unit current, so 0.21 % noise there is large beside the small probes the tau fits read. The pedestal trades the log-domain DPI's wide dynamic range for linearity. A classic DPI keeps the noise proportional to the signal, but its log-domain nonlinearity then fails charge (4.4–10 times the line).

### 3. The active dendrite is the kernel that gains most

The trigger (a rectifying mirror into a translinear normaliser), the boost (a translinear product) and both DPIs are all native weak-inversion circuits. At 100 times biology on chip, the calibrated design passes the biological verdict on 8/8. The functional verdict passes on 6/8, with the worst boost NRMSE at 1.04 of its line. It draws 177 nW of analogue current. It is also the only accelerated design that holds at ±10 K, with full compensation (8/8, 8/8).

Reading the boost and plateau back at 12 bits in real time fails NRMSE even on the ideal chip (2.34). The kernel should hand its output to the next analogue stage, not to the host.

### 4. The NMDA Mg2+ block is native, but the conductance chain is not yet accurate enough

A differential pair produces the Jahr–Stevens block's Boltzmann shape directly. In real time the gate metric passes (0.61) and so does coincidence (0.28). Charge does not (1.57): the product of conductance and driving force through a wide-range OTA carries the OTA's tanh compression and gain error. The engine form, which has no driving force, passes the functional verdict 8/8. Neither form passes the other target (0/8), as on the AN231E04, where the engine-versus-biology cross was also 0/8.

### 5. Seconds-long time constants are the worst fit

At a 2 s homeostasis tau the adaptive threshold needs 5.4 times more than 100 pF to stay above the 10 pA floor. The real-time design runs one bias at 1.85 pA, where FG programming error grows. It passes the functional verdict 8/8 and the homeostasis tau (0.78). The closed-loop adaptation metric fails on half the chips (1.75), and nothing holds at ±10 K. On the AN231E04, the same kernel needs a cascade above 3.84 s and passes at worst ratio 0.55.

### 6. Temperature: ratios drift, so only re-targeting works

The FG bootstrap reference cuts the absolute time-constant drift from 2.03 %/K to 0.15 %/K (SHAH18, measured). Every pedestal, mirror gain and translinear ratio is still a programmed current ratio R, and it drifts as `R^(T0/T)`:

- a pedestal of 30 moves about 10 % over 10 K;
- a pedestal of 300 moves about 17 %;
- the sigmoid slopes move 3.3 %.

With *none* or *global* compensation every design fails at ±10 K. With *full* compensation (biases re-targeted per temperature, assumed 0.2 % residual) the synaptic filter (8/8, 7/8) and the active dendrite (8/8, 8/8) hold. A deployed FG kernel therefore needs either a temperature-controlled board or a temperature-indexed re-programming table. At about 0.5 s per targeted device (KIM16), a kernel with ten biases takes about 5 s to re-target.

The AN231E04 has no such term. Its switched-capacitor time constants are capacitor ratios times a clock, and the measured leak (2 ± 2 Cout units × Hz) is its only drift.

### 7. The native gate form does not reproduce Hodgkin–Huxley

Each of the soma's gates is fitted, over −90 to 40 mV, by a differential-pair Boltzmann for its steady state and two subthreshold exponentials plus a constant for its rate:

- the M-current gate p is exact, since its rates already have this form;
- m fits to 0.017 (steady state) and 0.11 (|ln tau|);
- n fits to 0.048 and 0.13;
- h's steady state fits to 0.007, but its tau is off by up to a factor of 2.5.

On an ideal chip with linear driving forces, the fitted cell already fails: F-I misses by up to 80 %, rheobase by 17 %, coincidence 3.9 times the line. The chip's errors add to that floor (worst 17, binding F-I) but do not cause it. At 100x the largest bias is also about 390 nA, outside weak inversion; the fastest gate tau is 0.038 ms.

A subthreshold soma that keeps the biology needs channel circuits with the alpha/beta forms themselves (sums of exponentials and the `x / (1 − e^{−x})` form), as Natarajan and Hasler built on the RASP 3.0 (NAT18), not the single thermodynamic form. This is the clearest case where simplifying the gate loses the neuron.

## AN231E04 against subthreshold FG, kernel by kernel

The AN231E04 results are the committed `--device pika-measured` summaries in `docs/ames/results/*-2026-12-09/` (all SIMULATED, with the measured host path and leak).

| Kernel | AN231E04 best (verdicts, per chip) | Subthreshold FG best (verdicts, per chip) | What binds the AN231E04 | What binds subthreshold FG |
|---|---|---|---|---|
| Synaptic filter | step-locked, analogue sum, 12–16-bit, synced: 8/8, 8/8; 1 (analogue I/O cells) | real-time, 100 pF off chip, 12-bit: 8/8, 8/8; 8 (pins) | I/O cells; a converter of 14 bits or more for the NRMSE | pins for off-chip capacitors; kT/C noise if sped up; temperature |
| NMDA gate, engine | host gate, 16-bit, synced: 8/8, 8/8 (worst 0.72); 3 | real-time, 12-bit: 8/8, 6/8; 9 | 8-bit LUT for an on-chip gate (lut-gate 0.42 at 1/chip) | charge through the DPI chain; temperature |
| NMDA gate, biology | bio/host, 16-bit: 8/8 (worst 0.21); 3 | real-time: 8/8, 2/8; 9 | the host computes the block | the OTA driving force (charge 1.57); the block itself is native and passes |
| Active dendrite | host trigger, 12-bit: 8/8, 8/8; 3 | native/cal, 100x on chip: 6/8, 8/8 at 177 nW; 5 | the comparator trigger fails (curve 0.83); the host computes the trigger | boost NRMSE 1.04; a 12-bit host read of the boost fails |
| Adaptive threshold | cascade/clamp, 16-bit, synced: 8/8 (worst 0.55); 1 | real-time: 8/8, 4/8; 9 | homeostasis above 3.84 s needs a cascade | 2 s tau below the 10 pA floor on 100 pF; closed-loop adaptation 1.75 |
| STP | split, u on chip, 16-bit, synced (worst 0.06); 3 | real-time, 12-bit: 7/8, 8/8; 9 | clock lattice and host writes | release NRMSE 1.03 |
| Soma | not committed (WIP branch) | fails on an ideal chip (floor 15) | — | the gate form (finding 7) |

Across the two devices:

| Property | AN231E04 (switched capacitor) | Subthreshold FG (RASP 3.0 model) |
|---|---|---|
| Exponential, sigmoid, product | emulated: 8-bit LUT CAM or piecewise-linear chain | native: weak-inversion transistor, differential pair, translinear loop |
| Time | clocked; tau from a capacitor ratio and an even-divider clock (measured to 4.07 s at a 62.7 Hz CAB clock) | continuous; tau from a bias current, at most 3.7 ms on 1 pF, so a speed-up or off-chip capacitors |
| Resolution | 8-bit capacitor codes | FG programming < 1 %; 7-bit DACs; 12-bit ramp ADC |
| Temperature | ratios and clock: stable; leak about doubles every 8–10 °C (inferred) | `U_T = kT/q` everywhere; ratios drift as `R^(T0/T)`; needs re-targeting |
| Power | about 30–250 mW per chip (datasheet model: 4.6 mA + 5.2 mA per active op-amp at 3.3 V) | 0.14–20 µW analogue per kernel; the processor's step loop dominates (10 mW, assumed) |
| Calibration | offset and gain trims at 8 bits | per-chip measurement of each tau and gain (14-bit, about 7 ms each), plus per-temperature re-targeting |
| Availability | in hand (Pi.Ka on crowpi2) | not sold (remote access only) |

**Kernels that benefit from true weak inversion:**

- the active dendrite (every block native, sub-µW, holds over temperature with re-targeting);
- the synaptic filter (the DPI is the textbook synapse);
- STP (the release product is one translinear loop);
- the NMDA Mg2+ block (a differential pair is the Boltzmann);
- potentially the soma, once channel circuits use the full alpha/beta forms.

**Kernels that do not benefit:**

- the adaptive threshold: seconds-long time constants fight the leakage floor, and the AN231E04's clocked sections handle them better.

## Recommended designs (SIMULATED)

None is ready for hardware. In order of promise:

1. **Active dendrite, native/cal, on chip at 100x.**
   - Circuit: two pedestal DPIs (calcium, plateau; pedestal 300, 1 pF); the trigger as a rectifying mirror into a translinear normaliser; the boost as a translinear product.
   - Output to the next analogue stage, not to the host.
   - Five per chip, limited by the processor's input streaming.
   - Calibrate each tau and gain per chip; re-target per temperature.
   - Open: the functional verdict is at 6/8 (boost NRMSE 1.04).
2. **Synaptic filter, dpi-pedestal/cal/real-time/12-bit.**
   - Circuit: three pedestal DPIs (pedestal 30) on 100 pF off-chip capacitors, summed on a wire.
   - Inputs from a DAC (membrane potential) and PWM; output read by one 12-bit ramp ADC channel each step.
   - Eight per chip, limited by analogue pins.
   - Calibrate per chip; re-target per temperature.
3. **STP, deficit/cal/real-time/12-bit.**
   - Circuit: two pedestal DPIs for `u − U` and `1 − x` (pedestal 30, headroom 3), with the translinear release product.
   - The release is read each step.
   - Biological verdict 8/8, functional 7/8.
4. **NMDA gate, engine/dpi-pedestal/cal/real-time/12-bit**, as the synaptic filter's NMDA branch alone.

Not recommended: the adaptive threshold (use the AN231E04's clocked cascade) and the soma (the gate form fails first).

## Hardware options

Nothing was bought, requested or signed up for. Prices and access are as read on public pages on 9 Dec 2026.

| Option | What it is | Subthreshold? | Access | Fit for this study |
|---|---|---|---|---|
| Georgia Tech RASP 3.0 / 3.0a SoC FPAA | The modelled device: 98 CABs, FG biases, MSP430 | yes, native | not sold; the group offers remote access to approved users by e-mail; board designs and tools are open (tools run in an Ubuntu 12.04 VM) | the direct check of every number here; needs the user to approach the group |
| ALD EPAD matched-MOSFET arrays (ALD1106, ALD110800) | discrete matched nFET/pFET arrays with programmable thresholds | yes, any bias | catalogue parts, about $5.57-8.86 (ALD1106) and €9.94 (ALD110800) | the cheapest real check: one DPI and one differential-pair sigmoid on a breadboard, at biological time with nF capacitors, read by an external ADC |
| Tiny Tapeout analogue tile (sky130) | a custom analogue tile on a shared shuttle | yes, custom | 70 € per tile, minimum 140 €, 2026 shuttles | a DPI, a sigmoid and a translinear product on silicon, months of turnaround |
| SynSense DYNAP-SE2 | mixed-signal neuromorphic chip with DPI synapses and AdEx neurons | yes, fixed circuits | no public purchase information | not configurable at the circuit level; a check of the DPI noise and mismatch figures only |
| BrainScaleS-2 (EBRAINS) | accelerated analogue AdEx neurons, 1000x | no (above threshold) | free research access through EBRAINS | tests time acceleration, not weak inversion |
| Aspinity AML100 | analogue ML front end | partly | evaluation kits, no public price; the Renesas page returned 404 | not a general FPAA |
| Innatera Pulsar | spiking-network microcontroller | mixed | DigiKey developer programme | fixed neuron circuits |

**Estate recommendation.** Keep the AN231E04 on the Pi.Ka as the deployed FPAA: it is the only part in hand, and its switched-capacitor time constants hold over temperature. Do not buy subthreshold hardware on these results alone. If the user wants a hardware check, the order is:

1. an ALD EPAD breadboard of one pedestal DPI and one differential-pair sigmoid on the CrowPi2 lab board, with its own ADC (no change to the Pi.Ka);
2. a Tiny Tapeout analogue tile if the breadboard confirms the noise and temperature terms;
3. RASP 3.0 remote access, which is the user's call to request.

Any hardware window that touches the Pi.Ka keeps at most one decoded byte off design at a time. The subthreshold breadboard sits beside the Pi.Ka, not on it: the Pi.Ka stays on its validated configuration (zero bytes off design) while the breadboard is measured. A side-by-side comparison that reconfigures the Pi.Ka changes one decoded byte, verifies, and only then the next.

## Limits

- **Simulation only.** Everything is simulated from papers. Many device figures are assumed:
  - the CAB element counts, pins, leakage, flicker, kappa spreads, power and moderate-inversion behaviour;
  - the noise model is kT/C on the log-domain node, with no 1/f spectrum beyond a static 0.3 % gain wander.
- **Biases above 100 nA.** Currents above 100 nA are flagged, but the simulator still treats them as exponential. The classic-DPI designs and the soma use them.
- **Temperature.** The temperature model is first-order: the measured SHAH18 drifts, the EKV ratio law and `U_T = kT/q`. The full-compensation residual is assumed.
- **The host.** The host is ideal apart from its converters. Input streaming is limited by an assumed 20 cycles per I/O on the 20 MHz MSP430.

## Metrics are PROPOSED

All thresholds are the existing PROPOSED ones from the kernel pages. The soma's metrics are new and PROPOSED. Two observations, not adopted (metric changes go to the project owner first):

- **The homeostasis tau.** It is fitted to the circuit's offset minus the *engine's* rest. A static rest error of a fraction of a percent therefore shows as a tau error. Fitting each system against its own rest, as the increment kernel already does, would separate the two.
- **The soma's floor.** The soma fails on its fit floor. Its metrics judge the cell, so the floor is the right result to report, not a reason to relax them.

## Open items

- **Isolate the cause of finding 2.** Add a noise-off option and confirm that kT/C noise, not another term, fails the accelerated tau metrics. Then try 2–5 pF on chip (fewer kernels per chip, less noise).
- **Soma channel circuits.** Build the alpha/beta rate forms from sums of exponentials (NAT18). Add a moderate-inversion model for the Na activation current.
- **Replace the assumed figures.** CAB element counts, pins and power, from the RASP 3.0 schematics and board files, which are open.
- **The AN231E04 soma.** Compare once the WIP soma branch (`feat/ames-kernel-soma-wip`) is committed.
- **A hardware check.** Only on the user's decision; see below.


## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device rasp-subthreshold \
    experiment subthreshold --out D [--kernels synaptic-filter,nmda-gate,active-dendrite,adaptive-threshold,stp,soma] \
    [--seed 1] [--device-seeds 8] [--temp-delta-k 10] [--threads N]
```

- **Determinism.** The run is deterministic from `--seed` (default 1). Two runs give byte-identical `summary.md` and `report.json`.
- **Run time.** About 2.5–3 minutes for all six kernels on this laptop, under 50 MB.
- **Output.** It writes `D/report.json` and `D/summary.md`; the committed copy is `docs/ames/results/subthreshold-2026-12-09/summary.md`.
- **Device facts.** `ames --device rasp-subthreshold device` prints the model and its facts. Other commands refuse this device with a hint.
- **No change to the AN231E04 results.** The kernel metric code was factored into `metrics_with` functions with no change to its arithmetic. The five `--device pika-measured kernel ...` summaries rerun byte-identical to the committed ones.
