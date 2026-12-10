# The whole brain in hardware circuits: a neuron's kernels fused into one analogue chain

> **Hardware status: SIMULATED.** No FPAA was programmed or measured, and no hardware action of any kind was taken for this study. It composes the kernel harnesses' designs into one circuit per neuron on device models, in `crates/aarnn-ames/src/whole_brain.rs`. The measured inputs are the harnesses' own: the Pi.Ka integrator leak bound (2 ± 2 Cout units × Hz) and the 62.7 Hz CAB clock floor of `--device pika-measured`. Everything else is ASSUMED, and every metric and verdict is PROPOSED. This is not a provenance record.

## Question

The [time-multiplex study](time-multiplex.md) kept the six AARNN kernels as separate circuits, with a host writing every input and reading every output each step. For 86.1 ± 8.1 billion neurons (Azevedo et al. 2009) that came to 5.2e11 chips at one kernel per chip, 3.4e11 with packing, 2.7e11 (19 GW) with causal multiplexing, and 1.5e10 (1.8 GW) only by giving up causality with 10 ms batches. The host I/O stayed at 1.4–1.5e15 converter samples/s.

The owner's question:

> "whilst the current compartmentalisation might require 2.7×10¹¹ chips at about 19 GW while keeping causality, what hasn't been explored yet is what would be needed for a combined set of kernels on a minimal number of chips such that the start and end of the circuit is at the most efficient stage of the stimuli traversal, in essence the entire brain being within hardware circuits."

So this study fuses a neuron's kernels into one analogue chain, so that only the neuron's own boundary leaves the chips. It asks six things:

1. **Where to cut.** Along the path bouton → synaptic gap → dendrite → soma → axon hillock → axon → bouton, what crosses each candidate boundary, per neuron and brain-wide, with fan-out? Is the spike after the hillock, sent as an address event, the cheapest cut? Can short-term plasticity (STP) sit on the presynaptic side, and where does that fail?
2. **Exact sharing.** Which stages are linear, so that one circuit can serve many synapses exactly (checked with the engine's own functions)? Which must stay per synapse?
3. **Fused-neuron resources.** The passing harness designs composed into one chain: op-amps, comparators, SARs, LUTs, I/O cells, clocks and capacitors on the AN231E04, and the same on a RASP 3.0-class floating-gate FPAA. Neurons per chip, chip-to-chip links and clock compatibility.
4. **End-to-end verdicts.** The core chain (three receptor filters, NMDA gate, adaptive threshold, soma) simulated tick by tick on 8 held-out device instances, judged functionally against the engine's composed neuron and biologically against the converged composition. Does the composition pass where its parts did?
5. **Synapses.** Where the weights can live, which chips are bound by synapses and which by neurons, and the address-event bandwidth.
6. **A bill of materials** for the whole brain on AN231E04 and RASP-class chips, and a derived requirement for a purpose-built chip at 1e6–1e7 chips, next to the time-multiplex figures. K = 1 throughout: no acceleration, no multiplexing.

Biomimicry is the aim. No kernel's biology is simplified here to make it fit: where something does not fit, it is reported as not fitting.

## Method

### Where to cut (question 1)

Each candidate cut is costed per neuron and brain-wide for 1e14 and 1e15 synapses (the range the time-multiplex study used, †) and mean rates of 0.1, 1 and 10 Hz. k is synapses per neuron. F is the number of distinct target chips a spike must reach: F = k when every target sits on another chip, or F = 1 + 0.25 k when 75 % of a neuron's targets share its chip (ASSUMED †: cortical connectivity is mostly local, but this fraction was not checked). An address event carries 37 bits (log2 of 86.1e9 neurons). A release amplitude adds 8 bits (ASSUMED). An analogue sample that crosses a digital link costs one ADC and one DAC conversion.

| Cut | What crosses |
|---|---|
| axon, after the hillock | the neuron's spike, as an address event multicast to each target chip |
| axon terminal, after presynaptic STP | the spike plus one release amplitude |
| bouton → synaptic gap | one release event per synapse |
| synaptic gap → dendrite | each synapse's conductance, sampled once per 1 ms step (12 bits) |
| dendrite → soma | the summed current once per step (16 bits), plus the axon cut |
| soma → hillock | the membrane potential at the membrane clock (32 kHz), plus the axon cut |

### Exact sharing (question 2)

Each stage is checked with the engine's own functions (`apply_synaptic_filter`, `apply_active_dendritic_compartment`, `stp_step`):

- **Superposition of the receptor filters**: f(a + b) − f(a) − f(b) for two independent input trains, with the membrane potential swept through −90 to −40 mV, for both NMDA gate forms.
- **Excitation and inhibition in the same step**: the Runner sums signed weights into one raw value per neuron and rectifies it. The check compares that with separate excitatory and inhibitory receptor pools on the held-out suite.
- **The active dendrite's nonlinearity**: f(2) + f(6) against f(8) at steady state.
- **STP's paired-pulse ratio** at 20 Hz for the engine defaults, a depressing set and a facilitating set.

### The fused chain (question 3)

The chain is built from the designs that passed their own harnesses:

- **Receptor filters**: the synaptic-filter design `step-locked/analogue-sum/12-16-bit/synced`. AMPA runs at 32 kHz, NMDA at 1 kHz and GABA at 8 kHz, with 12-bit input DACs.
- **NMDA gate**: a TransferFunction CAM (8-bit SAR and LUT) on the membrane potential, and a Multiplier CAM, as the NMDA-gate harness models them. Two forms are run:
  - the legacy input gate, 1 / (1 + exp(−0.04 (V + 40))), applied to each deposit;
  - the Mg2+ block B(V)(E − V) applied to the NMDA state. This is the engine's default network gate and the biological form (Jahr and Stevens 1990). The LUT holds it divided by 3.13, because the gate reaches −2.6 at +30 mV, outside the LUT's ±1.
- **Soma**: the soma harness's two picks at 32 kHz, both with the reset on the chip:
  - `lut-split-pwl/chip-reset/timed-refractory/bio-tuned` (7 op-amps; biological verdict 8/8 in its harness);
  - `lut-split/chip-reset/engine-tuned` (4 op-amps; functional verdict 8/8).
- **Adaptive threshold**: in parallel form, thr = α F + β S + rest offset, where F and S are the spike train filtered by the threshold decay (200 ms) and by the homeostasis decay (`AtReference::parallel_coeffs`). The harness's cascade form is not used. Its homeostatic coupling needs a gain of about 1.25e-4 per spike against an increment of 0.5, a capacitor of about half a unit at a 1 kHz pole. 8-bit capacitor codes cannot realise that.

They are laid out on two AN231E04s per neuron:

- **Chip F (front end)**: the AMPA, NMDA and GABA sections, the gate (SAR, LUT, Multiplier), and the slow homeostasis section. The slow section runs at 125 Hz and gets the spike count per 8 ms block on three digital lines into binary-weighted input capacitors. Two summing stages finish the chip:
  - stage 1: AMPA, NMDA, GABA and stage 2;
  - stage 2: the fast section, the slow section and a constant for the rest offset.

  Six inputs would exceed the four per op-amp, hence two stages. Stage 2 is gain-staged to its full range and weighted back into stage 1, so its small weights (down to 0.001 of full scale) stay within 8-bit capacitor ratios.
- **Chip S (soma)**: the soma, plus the fast threshold section at 1 kHz. The soma's comparator latches a spike, which switches a reference charge into the fast section at its next tick.
- **The boundary**: the only digital interface. Each step it adds up the incoming weighted events into one excitatory and one inhibitory value and writes them through two 12-bit DACs. It reads the spike, counts spikes for the slow section, and runs the soma's timed refractory release. Its timing is the ASSUMED timed sequencer of the time-multiplex study (1 µs latency, 50 ns jitter).
- **Weights in the summing stages**: calibrated two ways.
  - *Charge-matched*: one unit event gives the soma the engine's charge, in continuous time.
  - *Step-sampled*: the section state at the step's end equals the engine's per-step value. This is how the harnesses calibrated.

  The soma's realised current-input ratio is folded into the weights, since no host corrects it.

The gate's SAR samples the membrane potential once per step, at the step's start, and holds the LUT value for the step. That is how the engine and the converged composition hold the gate. One ablation lets the Mg2+ block follow V continuously instead.

Clocks are planned per chip from the 16 MHz ACLK: at most two system prescalers (1 or an even code up to 510), even CAB dividers up to 510, and at most six clock domains. Resources are checked against the AN231E04's 8 op-amps, 4 comparators, 4 SARs, 1 LUT, 32 capacitors (estimated counts), 7 I/O cells (one per analogue signal, one per two digital lines) and 6 clock domains. Power is the datasheet fit: 3.3 V × (4.6 mA + 5.2 mA per op-amp).

**RASP 3.0 class.** The [subthreshold study](subthreshold-fpaa.md) found no conductance-based soma that passes on that device class, even on an ideal chip. So no fused chain was simulated there. Its CAB and pin counts per kernel give a bound only.

### End-to-end verdicts (question 4)

**References.** Both compose the harnesses' own references:

- *Engine composed*: the engine's filter with the gate at the step-start membrane potential, then the threshold decay, the Izhikevich step and the threshold commit, at dt = 1 ms.
- *Converged composition*: the same filter per step, with the gate at the converged membrane potential, the current held over the step into the soma, integrated to convergence at 0.005 ms exactly as `kernel_soma::converged` does.

A unit test checks that both equal the soma harness's references on the composed current.

**Stimuli.** A synaptic version of the soma harness's suite:

- 100 excitatory afferents (weights U[0.5, 1.5]) and 25 inhibitory ones at a 5 Hz background, all Poisson;
- rate steps at 1.1–5 nominal rheobases (held out; training uses other amplitudes and seeds);
- a rate ramp;
- an Ornstein–Uhlenbeck-modulated rate;
- synchronous volleys at 0.85–1.6 times the engine's volley threshold;
- a strong inhibitory step and its release.

Every stimulus starts after a 1 s pre-roll at rest. The engine starts its threshold offset at 0, and the offset settles to its rest value over 200 ms. The chain cannot realise that start-up transient: it needs a DC input of about 1:630 of a spike's charge into the fast section. With the pre-roll, every reference and design starts from the resting steady state.

**Scoring.** The soma harness's metrics, limits and code are reused unchanged (`score_one`, `finish_steps`, `SomaThresholds`). The runs are:

- the full device on 8 held-out instances;
- chip F ideal;
- chip S ideal;
- both chips ideal (the design's floor);
- a diagnostic in which the receptor sections' summed output is replaced by the engine's step-held synaptic current, with the threshold path still on the chips;
- for the Mg2+ block, a continuous gate.

A "soma part" row runs the soma design alone, on the engine's composed current with the threshold written by the boundary, against the soma's own references. It shows what the soma does on synaptic input outside the fusion.

### Synapses, bill of materials and a derived chip (questions 5 and 6)

- **AN231E04**: per-chip counts come from the fused design. The weight store comes from the [triplet harness](kernel-stp.md) figure: a held value is forgotten within about 3.8 s (PR #115 †, not rechecked).
- **RASP class**: counts come from the device model (600,000 floating-gate parameters per chip, 98 CABs, 24 analogue pins).
- **The derived chip**: a requirement, not a design. For 1e6 and 1e7 chips:
  - neurons, synapses and events per chip;
  - the state capacitance per neuron from the engine's own time constants, τ = C U_T / (κ I), at 1, 10 and 100 pA biases;
  - the capacitor area per chip at 5–10 fF/µm² (ASSUMED †);
  - the bias power, from the OTAs per neuron of the RASP mapping.

## Answer in brief

All SIMULATED; every number below rests on the ASSUMED items in the method and in the summary's assumptions list.

- **Cut at the axon, after the hillock.** It is the cheapest boundary in every case costed. It carries one 37-bit address event per spike per target chip and needs no conversions:
  - per neuron, at 1 Hz with 1e14 synapses: 1.2e3 events/s, 4.3e4 bits/s;
  - brain-wide: 1.0e14 events/s and 3.7e15 bits/s, rising to 1e16 events/s at 1e15 synapses and 10 Hz;
  - if 75 % of a neuron's targets share its chip (ASSUMED †): 4 times less.

  Every other cut costs more:
  - per-synapse release events (bouton → gap): 1.5–1.6 times the bits;
  - each synapse's conductance (gap → dendrite): 1e17–1e18 samples/s;
  - a cut inside the neuron (dendrite → soma, soma → hillock): 1.7e14–5.5e15 conversions/s on top of the axon cut.

  For comparison, the time-multiplex host I/O was 1.4e15 conversions/s.
- **STP can sit on the presynaptic side only in the engine's form.**
  - The engine keeps one u and x per presynaptic neuron, shared exactly by all its synapses. Its release amplitude could ride on the spike event (8 more bits, +22 %).
  - Biology's STP depends on the target. With the engine's own `stp_step`, a depressing set gives a 20 Hz paired-pulse ratio of 0.53 and a facilitating set 1.83. One axon can do both, onto different targets (Markram et al. 1998 †; Reyes et al. 1998 †). A presynaptic circuit gives one ratio for all targets.
  - So biological STP sits on the target side, per synapse or per (axon, target class), next to the weights. The cut stays at the axon; the per-synapse state moves to the target's boundary.
- **Exact sharing.**
  - The receptor filters are linear. Superposition holds to 1.4e-14 (legacy gate) and 2.7e-14 (Mg2+ block) with V swept, so one AMPA, one NMDA and one GABA circuit per compartment serve all its synapses exactly. The voltage gate is common to the compartment.
  - Weights, release (a Bernoulli draw per synapse) and biological STP stay per synapse.
  - The active dendrite is not linear (f(2) + f(6) − f(8) = −0.045, 0.4 % of f(8)). It stays one circuit per compartment, per branch in biology.
- **A fused neuron takes two AN231E04s for the core chain, and at least three in full.**
  - Chip F (receptor filters, gate, homeostasis, summing) uses all 8 op-amps, all 7 I/O cells and both system prescalers. Chip S (soma and fast threshold) uses 8 op-amps with the biology-tuned soma and 5 with the engine-tuned one. Each neuron has three analogue links between its chips.
  - The active dendrite needs a third LUT, and STP has no on-chip design that runs without the host, hence at least three chips per neuron.
  - On a RASP 3.0-class chip the kernels' CAB and pin counts give 4 neurons per chip. No soma passes on that class, so that is a bound only.
- **End to end, the composition does not pass where its parts did.** Every part passed 8/8 in its own harness (each soma pick on the verdict it was tuned for). Composed, on 8 held-out instances:
  - *Legacy gate, biology-tuned soma*: the design floor (both chips ideal) passes the biological verdict (worst ratio 0.69). The full device passes 0/8 with charge-matched weights (worst 2.79, adaptation) and 3/8 with step-sampled ones. Neither chip binds alone: chip F ideal gives 3/8, chip S ideal 0/8. The soma alone on the same synaptic current fails 3 instances of 8 too (adaptation 2.66), so the soma harness's verdict does not cover synaptic input.
  - *Functional verdict*: 0/8 for every design, also at the floor. The engine-tuned soma fails adaptation even alone.
  - *Mg2+ block*: the biology-tuned soma passes 0/8 (adaptation 9.9). It passes 3/8 when the block follows V continuously instead of being held per step. The engine-tuned soma locks at about +10 mV after its first spike: its f(V) is flat above −40 mV, and the Mg2+ current reverses above 0 mV.
  - *The excitatory and inhibitory form matters*: separate excitatory and inhibitory pools (biology's form) instead of the Runner's rectified net fail the first-ISI metric by 4.6 times at the floor, where the net form passes.
- **Synapses bind memory, neurons bind chips.**
  - The AN231E04 cannot hold a weight: it forgets a held value within about 3.8 s (†). So the weights stay digital at the boundary: 0.2–2 PB at 16 bits per weight (ASSUMED). The chip count is set by neurons.
  - On a RASP 3.0-class chip, floating gates hold 600,000 parameters. The synapses then need 1.7e8–1.7e9 chips and the neurons 2.2e10, so it is bound by neurons, by 13–130 times.
- **Bill of materials.** The fused core chain needs 1.7e11 AN231E04s and 26 GW. With the active dendrite and STP it needs at least 2.6e11 and 39 GW. That is no better than the time-multiplex study's 2.7e11 chips at 19 GW: the chip count is set by what a neuron needs against what a chip has (13–16 op-amps for the core chain against 8; in full, a LUT each for the gate, the soma and the active dendrite against 1), and fusion does not change that. What fusion does cut is the boundary: 1.7e14 conversions/s, 8 times less than the 1.4e15 of the separate kernels. A RASP-class chain would need 2.2e10 chips at 0.2 GW, a bound only.
- **A purpose-built chip is bound by capacitance, not by events.**
  - At 1e6–1e7 chips, each chip holds 8.6e3–8.6e4 neurons and 1e7–1e9 synapses, and receives 1e6–1e10 synaptic events/s.
  - The engine's time constants (5 ms to 2 s) need 104 pF per neuron at 1 pA biases, or 1 nF at 10 pA. The whole brain's state capacitors fill 1.0e6–2.1e6 full-reticle dies at 1 pA, and 1.0e7–2.1e7 at 10 pA.
  - So 1e6 chips cannot hold the brain's time constants on the die at any bias of 1 pA or more. 1e7 chips need biases near 1 pA, ten times below the RASP model's lowest well-programmed current (10 pA), where its programming mismatch is about 3 times larger.
  - Bias power is small: 14 W brain-wide at 1 pA and 141 W at 10 pA (signal and event power not counted).

## Findings

### 1. Where to cut

At a 1 Hz mean rate, for 86.1e9 neurons. k is synapses per neuron (1,161 at 1e14, 11,614 at 1e15). Event cuts scale linearly with the rate; [the summary](results/whole-brain-2026-12-10/summary.md) and `report.json` hold 0.1 and 10 Hz too.

| Cut | Per neuron, 1e14 synapses: events/s, bits/s, conversions/s | Brain-wide, 1e14: events/s, bits/s, conversions/s | Brain-wide, 1e15: events/s, bits/s | 1e14 with 75 % local targets †: events/s |
|---|---|---|---|---|
| **axon, after the hillock** | 1,160; 4.3e4; 0 | 1.0e14; 3.7e15; 0 | 1.0e15; 3.7e16 | 2.5e13 |
| axon terminal, after presynaptic STP (engine form only) | 1,160; 5.2e4; 0 | 1.0e14; 4.5e15; 0 | 1.0e15; 4.5e16 | 2.5e13 |
| bouton → synaptic gap | 1,160; 6.4e4; 0 | 1.0e14; 5.5e15; 0 | 1.0e15; 5.8e16 | 2.5e13 |
| synaptic gap → dendrite | 1.2e6; 1.4e7; 2.3e6 | 1.0e17; 1.2e18; 2.0e17 | 1.0e18; 1.2e19 | 2.5e16 |
| dendrite → soma, plus the axon cut | 2,160; 5.9e4; 2,000 | 1.9e14; 5.1e15; 1.7e14 | 1.1e15; 3.8e16 | 1.1e14 |
| soma → hillock, plus the axon cut | 3.3e4; 5.5e5; 6.4e4 | 2.9e15; 4.8e16; 5.5e15 | 3.8e15; 8.1e16 | 2.8e15 |

- **The axon cut is the cheapest everywhere.** It moves the fewest bits in every case costed (a unit test checks this for every synapse count, rate and locality). It needs no conversions at all: the spike is already digital at the comparator.
- **A per-synapse release event costs more than a spike.** It carries a 47–50-bit synapse address and an 8-bit amplitude, and it cannot be multicast. So the bouton cut moves 1.5–1.6 times the axon cut's bits, even with the same locality.
- **Cutting inside the neuron always adds a crossing.** The dendrite → soma cut adds two conversions per step per neuron (1.7e14/s brain-wide). The soma → hillock cut adds the membrane potential at 32 kHz (5.5e15 conversions/s), more than the time-multiplex host I/O of 1.4e15.
- **Locality is the largest lever and it is ASSUMED.** If 75 % of a neuron's targets share its chip, the axon cut's traffic falls 4 times. The fraction (†) was not checked against a connectome here; it is an open item.

**STP and the presynaptic side.** The engine keeps STP per presynaptic neuron, so every synapse of the neuron sees the same release fraction u x. Sending that amplitude with the spike is exact for the engine and costs 8 bits more per event (+22 %). It fails for biology:

- With the engine's `stp_step` at 20 Hz, the paired-pulse ratio is 1.32 for the engine defaults, 0.53 for a depressing set (U 0.5, τ_rec 800 ms) and 1.83 for a facilitating set (U 0.05, τ_f 700 ms).
- In cortex, one axon depresses onto some targets and facilitates onto others (Markram et al. 1998 †; Reyes et al. 1998 †). A circuit on the presynaptic side produces one ratio for all targets.

So biological STP has to sit on the target side, per synapse or per (axon, target class). With the axon cut that is where the weights already are, in the target's boundary memory, so the cut does not move. The cost is state: two variables per synapse, updated on each event, digitally at the boundary.

### 2. Exact sharing

| Stage | Engine form | One circuit per | Evidence (engine functions) |
|---|---|---|---|
| AMPA, NMDA, GABA filters, legacy gate | first-order LTI filters; the gate scales each deposit by g(V) at the step's V | receptor type per compartment | superposition error 1.4e-14 on outputs up to 21 (3000 steps, V swept −90 to −40 mV) |
| AMPA, NMDA, GABA filters, Mg2+ block | first-order LTI filters; B(V)(E − V) multiplies the NMDA state | receptor type per compartment | superposition error 2.7e-14 on outputs up to 32 |
| excitation and inhibition in the same step | the Runner sums signed weights and rectifies the net | neuron (one raw value) | 2.6 % of held-out steps carry both; the rectified net differs from separate pools by 2.0 % of the total current |
| active dendrite | a trigger on the calcium state; the plateau gain multiplies the compartment's current | compartment (per branch in biology †) | f(2) + f(6) − f(8) = −0.045 at steady state (0.4 % of f(8)) |
| short-term plasticity | Tsodyks–Markram u and x per presynaptic neuron | presynaptic neuron in the engine; synapse (or axon × target class) in biology | paired-pulse ratios 1.32, 0.53 and 1.83 (above) |
| probabilistic release | a Bernoulli draw per synapse index and step | synapse | the draw is keyed by synapse index |
| axonal delay and attenuation | a step delay and a multiplicative factor per path | path: the factor folds into the weight, the delay is a timestamp | no analogue circuit needed |
| neuromodulatory gain, adaptive threshold, soma | per neuron | neuron | by construction |

What must stay per synapse: the weight, the release draw and, in biology, STP. All of these are digital state at the boundary. The analogue circuits that remain are per compartment (three receptor filters, the gate, and the active dendrite per branch) and per neuron (threshold, soma). That is what makes a fused per-neuron chain possible at all.

### 3. Fused-neuron resources

Two AN231E04s per neuron for the core chain (the same budget with either gate form):

| Chip | Blocks | Op-amps | Comparators | SARs | LUTs | Capacitors (est.) | Analogue I/O | Digital lines | I/O cells | Clocks | System prescalers | Power |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| F (front end) | AMPA, NMDA, GABA sections; gate (TransferFunction + Multiplier); slow homeostasis section; two summing stages | **8 of 8** | 1 | 2 | 1 | 28 | 5 | 3 | **7 of 7** | 4 | **2 of 2** | 0.152 W |
| S, biology-tuned soma | soma `lut-split-pwl` (7 op-amps); fast threshold section | **8 of 8** | 3 | 1 | 1 | 23 | 3 | 2 | 4 | 3 | 1 | 0.152 W |
| S, engine-tuned soma | soma `lut-split` (4 op-amps); fast threshold section | 5 | 1 | 1 | 1 | 15 | 3 | 2 | 4 | 3 | 1 | 0.101 W |

- **Clocks fit, with nothing to spare on chip F.**
  - Chip F needs 32 kHz (AMPA and the summing stages), 8 kHz (GABA), 1 kHz (NMDA) and 125 Hz (homeostasis). 32 kHz comes from system prescaler 1 (16 MHz / 500); the others from prescaler 500 (dividers 4, 32 and 256). That uses both of the chip's system prescalers.
  - Chip S runs 32 kHz, 2461.5 Hz (the soma's u) and 1 kHz from one prescaler (50).
  - All clocks are exact divisions of ACLK and phase-locked to the step.
- **Links per neuron.** Three analogue links between the chips: the current (F → S), the membrane potential for the gate (S → F) and the fast threshold state (S → F). The boundary has two DAC inputs (excitatory, inhibitory), three spike-count lines into chip F, and the spike out of chip S.
- **What does not fit.**
  - The active dendrite's passing on-chip design needs its own LUT, and both LUTs are taken.
  - STP has no on-chip design in its harness that runs without the host.
  - So a full neuron needs at least a third chip.
  - The engine's clamp of the threshold offset ([−2, 5]) is not realised either. The parallel form has no single state to clamp. It never acted on these suites (0.000 % of steps), but it is still a missing piece of the engine's behaviour.
- **Design violations reported.** Both soma designs' u range (the harness genome's headroom) is short of what this suite needs: 25.0 against 29.4 (legacy gate) and 33.2 against 39.6 (Mg2+ block). u at a rail is scored.
- **RASP 3.0 class.** The kernels' counts are 6.5 CABs and 3 off-chip capacitors for the synaptic filter, 4.67 CABs and 2 for the adaptive threshold, and 10.67 CABs for the soma: 21.84 CABs and 5 analogue pins per neuron. That is 4 neurons per chip, bound by the pins for the biological-time capacitors. No conductance-based soma passes on that class, even on an ideal chip (the [subthreshold study](subthreshold-fpaa.md)), so this is a bound, not a design.

### 4. End-to-end verdicts

Held-out suite, 8 device instances (ideal and diagnostic runs: 1). A ratio is the worst metric over its limit, so it passes at 1 or below. "Over the limit" lists the metrics that fail on the worst instance. The full table, with every ablation and both calibrations, is in [the summary](results/whole-brain-2026-12-10/summary.md).

**Legacy gate:**

| Design | Run | Functional | Biological | Worst ratio: functional / biological | Over the biological limit, worst instance |
|---|---|---|---|---|---|
| references only | the engine's composed neuron against the converged composition | n/a | 0/1 | n/a / 2.06 | adaptation 2.06, coincidence 1.84 |
| biology-tuned soma alone, on the engine's synaptic current | soma part | 0/8 | 5/8 | 3.96 / 2.66 | adaptation 2.66 |
| fused, biology-tuned soma, charge-matched | full device | 0/8 | 0/8 | 3.17 / 2.79 | adaptation 2.79, coincidence 1.21 |
| same | chip F ideal | 0/8 | 3/8 | 3.97 / 2.81 | adaptation 2.81, coincidence 1.01 |
| same | chip S ideal | 0/8 | 0/8 | 4.28 / 2.81 | adaptation 2.81 |
| same | **both chips ideal (design floor)** | 0/1 | **1/1** | 3.17 / **0.69** | none |
| same | floor, receptor sections replaced by the engine's step-held current (diagnostic) | 0/1 | 1/1 | 4.35 / 0.69 | none |
| same | floor, separate excitatory and inhibitory pools (biology's form) | 0/1 | 0/1 | 6.42 / 4.63 | first ISI 4.63, adaptation 2.83, coincidence 1.69 |
| fused, biology-tuned soma, step-sampled | full device | 0/8 | **3/8** | 4.35 / 2.77 | adaptation 2.77 |
| same | design floor | 0/1 | 0/1 | 2.73 / 1.83 | adaptation 1.83 |
| engine-tuned soma alone | soma part | 0/8 | 0/8 | 4.35 / 3.13 | F-I 1.11, adaptation 1.43, coincidence 3.13 |
| fused, engine-tuned soma, charge-matched | full device | 0/8 | 0/8 | 3.97 / 3.33 | adaptation 2.22, coincidence 3.33 |
| same | design floor | 0/1 | 0/1 | 2.31 / 3.23 | adaptation 2.24, coincidence 3.23 |

**Mg2+ block:**

| Design | Run | Functional | Biological | Worst ratio: functional / biological | Over the biological limit, worst instance |
|---|---|---|---|---|---|
| references only | | n/a | 0/1 | n/a / 1.77 | adaptation 1.44, coincidence 1.77 |
| biology-tuned soma alone | soma part | 0/8 | 7/8 | 16.98 / 7.87 | adaptation 7.87 |
| fused, biology-tuned soma, charge-matched | full device | 0/8 | 0/8 | 18.27 / 9.93 | adaptation 9.93, coincidence 1.95 |
| same | design floor | 0/1 | 0/1 | 12.25 / 6.47 | adaptation 6.47, coincidence 2.05 |
| same | **full device, the block following V continuously** | 0/8 | **3/8** | 4.16 / 2.97 | adaptation 2.97, coincidence 1.20 |
| engine-tuned soma alone | soma part | 0/8 | 0/8 | 9.33 / 8.08 | adaptation 8.08, coincidence 3.33 |
| fused, engine-tuned soma, charge-matched | full device and floor | 0/8 | 0/8 | 296 / 231 | first ISI 231, F-I 9.6: locks at about +10 mV after one spike |

What the tables say:

- **The parts' verdicts do not carry over.** In their own harnesses:
  - the biology-tuned soma passed the biological verdict 8/8;
  - the synaptic filter and the NMDA gate passed both verdicts 8/8;
  - the adaptive threshold passed both, with its clamp.

  Composed, no design passes either verdict on all 8 instances. The best is 3/8 biological (legacy gate with step-sampled weights; Mg2+ block with a continuous gate). No design passes the functional verdict on any instance, not even at the floor.
- **The design is sound at its floor; device spread and the soma's sensitivity fail it.** With both chips ideal, the legacy-gate chain with the biology-tuned soma passes the biological verdict (worst ratio 0.69). That is the same as when its receptor sections are replaced by the engine's own step-held current. So composition itself (filters, gate, two summing stages, threshold sections, links) loses nothing at the floor.
  - On the full device it fails on adaptation (spike-frequency adaptation on the rate steps) and coincidence.
  - Making either chip ideal recovers at most 3 instances, so no single chip binds.
  - The soma design alone, on the same synaptic current, already fails 3 instances of 8 on adaptation. The soma harness's own suite (smooth currents) did not expose that.
- **The functional verdict fails because of the soma designs.** The engine-tuned soma fails adaptation even alone (4.35), and at the floor of the fused chain (2.31). On Poisson-driven synaptic current it does not reproduce the engine's 1 ms Euler neuron.
- **The Mg2+ block exposes two things.**
  - Holding the block for a step at the step-start membrane potential, as the engine and the converged composition do, amplifies small timing differences. A step that starts on a spike's upstroke holds a far larger (or, above 0 mV, reversed) drive for the whole millisecond. Letting the block follow V continuously, as in biology, does better on the full device (3/8, worst 2.97) than the per-step design does at its floor (6.47). The references themselves hold the gate per step.
  - The engine-tuned soma's f(V) is flat at about 4 above −40 mV, a range the engine's 1 ms step never lingers in. With the Mg2+ current reversing above 0 mV, the fused neuron settles at about +10 mV after its first spike and never fires again. Its functional pass in the soma harness did not test f(V) there.
- **The excitatory and inhibitory form is not a detail.** The Runner rectifies the signed sum of a neuron's inputs. Biology has separate receptor pools. The two differ by only 2.0 % of the current on this suite, but feeding the chain separate pools while the references use the net fails the first ISI by 4.6 times at the floor. A near-rheobase second spike moves by 60 ms. The chain therefore keeps the Runner's form at the boundary; changing the Runner is proposal 1.
- **Calibration.** Charge-matched weights pass at the floor and step-sampled ones do not (worst 1.83). On the device, step-sampled ones pass more instances (3/8 against 0/8). Neither is a pass.

Active dendrite and STP are not in the simulated chain: this study did the four core kernels end to end and reports those two as open.

### 5. Synapses

| Device | Where the weights live | Chips by synapses | Chips by neurons | Binding |
|---|---|---|---|---|
| AN231E04 | not on the chip: a switched-capacitor state forgets a held value within about 3.8 s (triplet harness, PR #115 †, not rechecked). Digital at the boundary: 1e14–1e15 × 16 bits = 0.2–2 PB of sequencer memory (word size ASSUMED) | none on chip (per-synapse STP on chip would need 3.3e13–3.3e14 chips, from the time-multiplex study) | 1.7e11 (2 per neuron) | neurons |
| RASP 3.0-class FG FPAA | floating gates, non-volatile, 600,000 parameters per chip | 1.7e8–1.7e9 | 2.2e10 (4 per chip) | neurons, by 13–130 times |

- **Address events.** With the axon cut, the network carries 1e13–1e16 events/s brain-wide (1e14–1e15 synapses at 0.1–10 Hz, every target off-chip), or 4 times less with 75 % local targets †.
- **Floating-gate weights cannot follow plasticity at biological rates by reprogramming.** Reprogramming takes 0.5 s per targeted device (ASSUMED). STDP and STP would have to change the weight in a circuit (a floating-gate injection or tunnelling path per synapse) or in the boundary's digital memory.

### 6. Bill of materials

For 86.1 ± 8.1 billion neurons; every chip and power figure scales with the count (± 9.4 %). Power counts the FPAAs only, not the sequencers, converters or memory.

| Architecture | Chips | Power | Boundary conversions/s | Status |
|---|---|---|---|---|
| time-multiplex study: one kernel instance per chip | 5.2e11 | 30–31 GW | 1.4e15 | from [time-multiplex.md](time-multiplex.md) |
| time-multiplex study: packing, K = 1 | 3.4e11 | 27–29 GW | 1.4e15 | same |
| time-multiplex study: timed sequencer, causal multiplexing | 2.7e11 | 19 GW | 1.4e15 | same |
| time-multiplex study: 10 ms batches (not causal) | 1.5e10 | 1.8 GW | 1.4e15 | same |
| **fused core chain, AN231E04 (this study)** | **1.7e11** | **26 GW** | **1.7e14** | SIMULATED; no active dendrite or STP; best end to end on the full device: functional 0/8, biological 3/8 |
| fused full chain with active dendrite and STP, AN231E04 | ≥ 2.6e11 | 39 GW | 1.7e14 | estimate, not simulated |
| fused chain, RASP 3.0-class FG FPAA | 2.2e10 | 0.2 GW | 1.7e14 | bound only: no soma passes on that class |

- **Fusing does not shrink the AN231E04 count.** The count follows what a neuron needs against what a chip has: 13–16 op-amps for the core chain against 8 per chip, and in full a LUT each for the gate, the soma and the active dendrite against one per chip. Taking the kernels apart or putting them together changes that little: 1.7e11 for the core and at least 2.6e11 in full, against 2.7e11 with causal multiplexing. The power is higher (26 GW for the core, 39 GW in full, against 19 GW) because every chip runs nearly all of its 8 op-amps.
- **Fusing does shrink the boundary.** With only the neuron's own input and output leaving the chips, the converters fall from 1.4e15 to 1.7e14 samples/s, 8 times less. The digital event traffic (1e13–1e16 events/s) is unchanged: it is the axon cut, and no architecture removes it.
- **The 10 ms batching figure (1.5e10) stays out of reach causally.** No causal configuration in either study comes within an order of magnitude of it on the AN231E04.

**A purpose-built chip: what it would have to do.** This is a requirement derived from the engine's own parameters, not a design.

| Chips | Neurons per chip | Synapses per chip | Spikes out per chip per s | Synaptic events in per chip per s | Address-event bits out per chip per s (F = k) | Capacitor area per chip at 1 / 10 / 100 pA (mm²) | Bias power per chip at 1 / 10 / 100 pA |
|---|---|---|---|---|---|---|---|
| 1e6 | 8.6e4 | 1e8–1e9 | 8.6e3–8.6e5 | 1e7–1e10 | 3.7e8–3.7e11 | 890–1800 / 8900–1.8e4 / 8.9e4–1.8e5 | 14 µW / 141 µW / 1.4 mW |
| 1e7 | 8,610 | 1e7–1e8 | 861–8.6e4 | 1e6–1e9 | 3.7e7–3.7e10 | 89–180 / 890–1800 / 8900–1.8e4 | 1.4 µW / 14 µW / 141 µW |

- **Capacitance is the binding requirement.** In subthreshold circuits τ = C U_T / (κ I). The engine's state time constants are:
  - AMPA 5 ms, NMDA 100 ms, GABA 10 ms;
  - threshold 200 ms, homeostasis 2 s, recovery u 50 ms;
  - dendritic calcium 120 ms, plateau 350 ms;
  - STP recovery 800 ms and facilitation 200 ms.

  Together they need 104 pF per neuron at 1 pA biases, 1 nF at 10 pA and 10 nF at 100 pA (κ 0.7). At 5–10 fF/µm² (ASSUMED †) the whole brain's state capacitors fill 1.0e6–2.1e6 full-reticle dies at 1 pA, 1.0e7–2.1e7 at 10 pA and 1.0e8–2.1e8 at 100 pA (about 858 mm² per reticle, †).
- **So 1e6 chips is not reachable with on-die capacitors at any bias of 1 pA or more, and 1e7 chips needs biases of about 1 pA.** That is ten times below the RASP model's lowest well-programmed current (10 pA); below it the model's programming mismatch grows as the square root of 10 pA / I, about 3.2 times at 1 pA. The model's leakage at an internal node (1 fA) is 0.1 % of a 1 pA bias, but at a pad (1 pA) it equals the bias, so the capacitors would have to be on the die. Ways around it are open items, each with its own cost to biology:
  - time constants held by a digital or switched-capacitor state per neuron;
  - capacitance multipliers;
  - slower biases with leakage compensation.
- **Events are not the problem.** 1e6–1e10 synaptic events in per chip per second, and up to 3.7e11 address bits out, are within what digital address-event routers handle per chip (an order-of-magnitude statement, †).
- **Bias power is small.** 65.5 OTAs per neuron (the RASP mapping) at 2.5 V draw 14 W for the whole brain at 1 pA, 141 W at 10 pA and 1.4 kW at 100 pA, against the brain's commonly cited 20 W †. Signal, event and memory power are not counted.

## Hardware layouts that would need decoding

None of this was tried on hardware; no hardware action was taken. Every layout below is undecoded and ASSUMED. Each would be decoded on the Pi.Ka under the standing rule: **at most one decoded byte off a verified design at a time**, verified and restored before the next.

1. **Analogue links between chips.** An output cell of one AN231E04 into an input cell of another, buffered. Its gain error (0.1 %) and offset (250 µV) are ASSUMED.
2. **SumInv stages with four and three inputs**, and a constant reference input into one of them.
3. **The TransferFunction CAM (8-bit SAR + LUT) on the membrane potential, and the Multiplier CAM.** Neither is decoded. The SAR's conversion phase (once per step, at the step's start) is ASSUMED controllable.
4. **The spike latch.** The soma comparator switches a reference charge into a switched-capacitor section, cleared at the section's tick.
5. **Binary-weighted input capacitors switched by digital lines** (the spike count into the slow section).
6. **The soma's own undecoded layouts**, as listed in [kernel-soma.md](kernel-soma.md) (chip reset, LUT split, PWL kinks).

## Proposed changes (for the user to decide)

No existing verdict, metric, threshold or engine behaviour was changed. Proposed:

1. **Separate excitatory and inhibitory pools in the Runner (engine behaviour, PROPOSED).** The Runner sums a neuron's signed inputs and rectifies the net into either the excitatory or the inhibitory receptors. Biology activates both pools, each with its own kinetics. On this suite the two differ by 2.0 % of the current, yet the difference moves a near-rheobase second spike by 60 ms (first ISI 4.6 times over its limit). Separate pools are also the natural form for hardware: one DAC per pool, with no sign decision at the boundary. This study keeps the Runner's form so that its verdicts judge the engine as it is.
2. **Score the synaptic-filter harness on delivered charge too (PROPOSED).** The harness compares the section state at the end of each step. A soma integrating in continuous time sees the charge over the whole step. At the floor, charge-matched weights pass and step-sampled ones do not (worst 1.83), so a charge metric would catch designs that pass the harness but feed a continuous soma the wrong drive.
3. **A composed-neuron verdict (new, PROPOSED).** Every part passed its own harness, and no composition passed on all 8 instances. Before a kernel design is treated as fit for a fused neuron, the end-to-end runs of this study (or a cheaper version of them) could be a required verdict, with its own limits.
4. **A continuous-time composed reference for biology (PROPOSED).** The converged composition still holds the gate and the synaptic current over each 1 ms step, as the engine does. For the Mg2+ block that hold amplifies timing differences (section 4). A reference with the gate following V and the receptor current integrated continuously would be the right biological target. The two references already disagree with each other (worst 2.06 legacy gate, 1.77 Mg2+ block), so the biological verdict currently judges designs partly against the engine's step structure.
5. **Soma harness: synaptic currents and an f(V) check (PROPOSED).** The soma harness tunes and judges on smooth currents. On Poisson-driven synaptic current the biology-tuned soma fails 3 instances of 8 alone, and the engine-tuned soma's flat f(V) above −40 mV locks it up with a reversing NMDA current. A synaptic stimulus set and a check of f(V) over the whole range a composed neuron visits, up to the spike cut-off at +30 mV, would expose both in the harness itself.

## Open items

- **The active dendrite and STP are not in the simulated chain.** The active dendrite's on-chip design needs its own LUT (both are taken), and STP has no on-chip design that runs without the host. The full-chain figures (≥ 2.6e11 chips, 39 GW) are estimates.
- **The threshold clamp is not realised.** The parallel threshold has no single offset to clamp to [−2, 5]. The clamp never acted on these suites (0.000 % of held-out steps), but a stimulus that drives it would.
- **No functional pass.** No fused design meets the engine's composed neuron on any instance, not even at the floor. Both soma picks are the binding cause (section 4); retuning the soma on synaptic current was not done.
- **Soma u range.** Both soma genomes' u headroom is short of this suite's range (25.0 against 29.4 with the legacy gate, 33.2 against 39.6 with the Mg2+ block). Raising it means retuning the soma, which was not done.
- **The Mg2+ block.** The per-step hold at the step-start potential amplifies timing differences; the continuous gate does better on the device (3/8) but is judged against references that hold the gate per step (proposal 4). The engine-tuned soma's lock-up at about +10 mV is open.
- **Coverage.** Engine defaults only (RS preset, default time constants, no GA corners), seed 1, 8 held-out instances, one stimulus suite.
- **The biological target for the Mg2+ block** is the engine's Mg2+-block neuron at convergence, not a conductance-based synapse model.
- **Locality.** The 75 % share of targets on the same chip (†) was not checked against a connectome. It changes the event traffic 4 times.
- **Weight storage figures.** The 3.8 s forgetting of a held value on the AN231E04 (PR #115 †) was not rechecked here. The 16-bit weight word and the 8-bit release amplitude are ASSUMED.
- **Power.** FPAA power only; sequencers, converters, routers and weight memory are not counted. The derived chip's bias power excludes signal and event power.
- **The derived chip is a requirement, not a design.** Its capacitor area binds at every bias of 1 pA or more for 1e6 chips. Ways around it (digital or switched-capacitor state for the slow time constants, capacitance multipliers, slower biases with leakage compensation) each need their own check against biology.
- **Every hardware layout is undecoded** (see above), including the analogue links between chips.
- **The brain-power comparison** (about 20 W) is a commonly cited figure, not a result of this study.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    experiment whole-brain --out D
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8); `--threads` sets the worker count (0 = all). Two runs give byte-identical `report.json` and `summary.md`; [results/whole-brain-2026-12-10/summary.md](results/whole-brain-2026-12-10/summary.md) reproduces byte for byte.
- **Genomes.** By default the run reruns the soma and synaptic-filter harnesses to get their picks, as their own runs do. `--pinned` uses the picks that rerun gave on 10 Dec 2026 instead and skips the harnesses; its summary differs from the default run's only in the line naming the genomes' source.
- **Run time.** About 80 s on a loaded laptop (about 17 s with `--pinned`).
- **Output.** `D/report.json` and `D/summary.md`. Only the summary is kept under `results/`; the report (about 600 KB) holds every trace statistic, per-instance score and boundary cost.
