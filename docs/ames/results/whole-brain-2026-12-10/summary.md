# The whole brain in hardware circuits (SIMULATED)

Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Boundary: timed sequencer (ASSUMED). Held-out verdicts over 8 device instances; every metric and verdict PROPOSED; unmeasured figures ASSUMED. Genomes: rerun of the soma and synaptic-filter harnesses (seed 1, 8 instances, measured Pi.Ka host path, as their own runs).

## 1. Where to cut

Brain-wide traffic at 1 Hz mean rate for 86.1e9 neurons; k = synapses per neuron, F = distinct target chips per spike. Conversions count an ADC and a DAC per analogue sample crossing a digital link.

| Cut | Signal | Valid for | Events/s (1e14 syn, F = k) | Bits/s | Conversions/s | Events/s (1e15 syn, F = k) | Bits/s | Events/s (1e14, local †) |
|---|---|---|---|---|---|---|---|---|
| axon, after the hillock | the neuron's spike as an address event, multicast to each target chip | engine and biology | 1.0e14 | 3.7e15 | 0 | 1.0e15 | 3.7e16 | 2.5e13 |
| axon terminal, after presynaptic STP | spike plus one release amplitude per spike | engine only (STP per presynaptic neuron); biology's STP is per terminal and target-dependent | 1.0e14 | 4.5e15 | 0 | 1.0e15 | 4.5e16 | 2.5e13 |
| bouton -> synaptic gap | a release event per synapse (STP and stochastic release at the source) | engine and biology (release per synapse) | 1.0e14 | 5.5e15 | 0 | 1.0e15 | 5.8e16 | 2.5e13 |
| synaptic gap -> dendrite | each synapse's conductance, sampled once per engine step | engine and biology | 1.0e17 | 1.2e18 | 2.0e17 | 1.0e18 | 1.2e19 | 2.5e16 |
| dendrite -> soma (plus the axon cut) | the summed synaptic current once per engine step, plus the spike events | engine and biology | 1.9e14 | 5.1e15 | 1.7e14 | 1.1e15 | 3.8e16 | 1.1e14 |
| soma -> hillock (plus the axon cut) | the membrane potential at the membrane clock (32000 Hz), plus the spike events | engine and biology | 2.9e15 | 4.8e16 | 5.5e15 | 3.8e15 | 8.1e16 | 2.8e15 |

The time-multiplex study's host I/O was 1.4e15-1.5e15 conversions/s.

## 2. Exact sharing

| Stage | Engine form | Shared per | Evidence (engine functions) | Biology |
|---|---|---|---|---|
| AMPA/NMDA/GABA filters with the legacy-gate (excitatory inputs, membrane potential varying) | first-order LTI filters; the gate scales each deposit by g(V) at the step's V | receptor type per compartment (one filter for all synapses of a type) | superposition f(a + b) - f(a) - f(b): largest 1.42e-14 on outputs up to 21.1 (3000 steps, two independent input trains, V swept -90..-40 mV) | receptor kinetics superpose while the conductances are small; the voltage factor is common to the compartment |
| excitation and inhibition arriving in the same step | the Runner sums signed weights into one raw value per neuron and rectifies the net (exc = max(raw, 0), inh = max(-raw, 0)) | neuron (one raw value) | held-out suite: 2.6 % of steps carry both; the net-rectified current differs from separate receptor pools by 1.97 % of the total |current| (engine V) | AMPA/NMDA and GABA are separate receptor pools on separate synapses (Dale's principle): inhibition does not cancel excitation before the receptors. The fused boundary keeps the engine form; see proposed changes |
| AMPA/NMDA/GABA filters with the mg-block (excitatory inputs, membrane potential varying) | first-order LTI filters; B(V)(E - V) multiplies the total NMDA state | receptor type per compartment (one filter for all synapses of a type) | superposition f(a + b) - f(a) - f(b): largest 2.66e-14 on outputs up to 32.1 (3000 steps, two independent input trains, V swept -90..-40 mV) | receptor kinetics superpose while the conductances are small; the voltage factor is common to the compartment |
| active dendrite (calcium, plateau, boost) | trigger over / (1 + over) of the calcium state, plateau gain multiplying the compartment's current | dendritic compartment (it acts on the summed current; not shareable across compartments) | steady output for inputs 2, 6 and 8: 2.744, 8.322, 11.111; f(2) + f(6) - f(8) = -0.045 (0.4 % of f(8)) | dendritic spikes and plateaus are local to a branch (Losonczy and Magee 2006 †; Polsky et al. 2004 †): one circuit per branch, not per neuron |
| short-term plasticity (release fraction) | Tsodyks-Markram u and x per presynaptic neuron (`stp_step`, one parameter set per neuron) | engine: presynaptic neuron (exact: every synapse of the neuron sees the same u x). Biology: synapse | paired-pulse ratio at 20 Hz with `stp_step`: engine defaults 1.32; a depressing set (U 0.5, tau_rec 800 ms) 0.53; a facilitating set (U 0.05, tau_f 700 ms) 1.83. One shared circuit gives one ratio for all targets | the same axon depresses onto one target type and facilitates onto another (Markram et al. 1998 †; Reyes et al. 1998 †): target-dependent STP must sit at the terminal, per synapse or per (axon, target class) |
| probabilistic release | a Bernoulli draw per synapse index and step (`should_release`) | synapse (its expectation is shareable, its realisation is not) | the draw is keyed by the synapse index: two synapses of one axon release independently | release is stochastic per active zone |
| axonal delay and attenuation | a delay in steps and a multiplicative attenuation per path (`compute_delay_and_attenuation`) | path: the attenuation folds into the weight exactly; the delay is a timestamp on the event | multiplicative factor on the delivered weight; integer step delay | conduction delays per axon branch; no analogue circuit needed for either |
| neuromodulatory gain, adaptive threshold, soma | a gain on the filter's output; the offset and the Izhikevich state per neuron | neuron | by construction | per neuron (the gain may be shared across a region) |

## 3. Fused-neuron resources (AN231E04)

### fused/legacy-gate/bio-soma/charge-matched

| Chip | Blocks | Op-amps | Comparators | SARs | LUTs | Caps (est.) | Analogue I/O | Digital lines | I/O cells | Clocks | SYS prescalers | Power | Over |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| F (front end) | AMPA, NMDA, GABA sections; NMDA gate: TransferFunction (SAR + LUT) on V, Multiplier on the NMDA input; slow homeostasis section (125 Hz, spike count on 3 digital lines); two summing stages (ampa, nmda, gaba, stage 2; fast, slow, constant) | 8 | 1 | 2 | 1 | 28 | 5 | 3 | 7 | 4 | 2 | 0.152 W | fits |
| S (soma) | soma lut-split-pwl (7 op-amps); fast threshold section (1 kHz, spike-latch input on chip) | 8 | 3 | 1 | 1 | 23 | 3 | 2 | 4 | 3 | 1 | 0.152 W | fits |

- chip F clocks: 125.0 Hz = 16 MHz / (500 x 256), 1000.0 Hz = 16 MHz / (500 x 32), 8000.0 Hz = 16 MHz / (500 x 4), 32000.0 Hz = 16 MHz / (1 x 500) (4 clocks, exact from ACLK; SYS [1, 500])
- chip S clocks: 1000.0 Hz = 16 MHz / (50 x 320), 2461.5 Hz = 16 MHz / (50 x 130), 32000.0 Hz = 16 MHz / (50 x 10) (3 clocks, exact from ACLK; SYS [50])
- soma current input ratio realised / wanted 1.0008 (folded into the weights); gate LUT scale 1.00, transfer error 0.006; threshold alpha 0.4723, beta 0.0278, rest offset -0.1496
- spike units (want / code): fast 0.6667 / 0.6842, slow 0.0833 / 0.0926; DAC full scales exc 14.85, inh 10.26
- weights wanted (stage 1: ampa, nmda, gaba, stage 2; stage 2: fast, slow, constant): 0.66973, 2.32618, -0.67182, 0.24032, -0.65878, -0.12765, 0.01357
- realised: 0.66972, 2.32609, -0.67179, 0.24031, -0.65877, -0.12766, 0.01357
- violations: soma: u range 25.01 below the 29.39 needed

### fused/legacy-gate/engine-soma/charge-matched

| Chip | Blocks | Op-amps | Comparators | SARs | LUTs | Caps (est.) | Analogue I/O | Digital lines | I/O cells | Clocks | SYS prescalers | Power | Over |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| F (front end) | AMPA, NMDA, GABA sections; NMDA gate: TransferFunction (SAR + LUT) on V, Multiplier on the NMDA input; slow homeostasis section (125 Hz, spike count on 3 digital lines); two summing stages (ampa, nmda, gaba, stage 2; fast, slow, constant) | 8 | 1 | 2 | 1 | 28 | 5 | 3 | 7 | 4 | 2 | 0.152 W | fits |
| S (soma) | soma lut-split (4 op-amps); fast threshold section (1 kHz, spike-latch input on chip) | 5 | 1 | 1 | 1 | 15 | 3 | 2 | 4 | 3 | 1 | 0.101 W | fits |

- chip F clocks: 125.0 Hz = 16 MHz / (500 x 256), 1000.0 Hz = 16 MHz / (500 x 32), 8000.0 Hz = 16 MHz / (500 x 4), 32000.0 Hz = 16 MHz / (1 x 500) (4 clocks, exact from ACLK; SYS [1, 500])
- chip S clocks: 1000.0 Hz = 16 MHz / (50 x 320), 2461.5 Hz = 16 MHz / (50 x 130), 32000.0 Hz = 16 MHz / (50 x 10) (3 clocks, exact from ACLK; SYS [50])
- soma current input ratio realised / wanted 1.0008 (folded into the weights); gate LUT scale 1.00, transfer error 0.006; threshold alpha 0.4723, beta 0.0278, rest offset -0.1496
- spike units (want / code): fast 0.6667 / 0.6842, slow 0.0833 / 0.0926; DAC full scales exc 14.85, inh 10.26
- weights wanted (stage 1: ampa, nmda, gaba, stage 2; stage 2: fast, slow, constant): 0.66973, 2.32618, -0.67182, 0.24032, -0.65878, -0.12765, 0.01357
- realised: 0.66972, 2.32609, -0.67179, 0.24031, -0.65877, -0.12766, 0.01357
- violations: soma: u range 25.01 below the 29.39 needed

### fused/mg-block/bio-soma/charge-matched

| Chip | Blocks | Op-amps | Comparators | SARs | LUTs | Caps (est.) | Analogue I/O | Digital lines | I/O cells | Clocks | SYS prescalers | Power | Over |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| F (front end) | AMPA, NMDA, GABA sections; NMDA gate: TransferFunction (SAR + LUT) on V, Multiplier on the NMDA output; slow homeostasis section (125 Hz, spike count on 3 digital lines); two summing stages (ampa, nmda, gaba, stage 2; fast, slow, constant) | 8 | 1 | 2 | 1 | 28 | 5 | 3 | 7 | 4 | 2 | 0.152 W | fits |
| S (soma) | soma lut-split-pwl (7 op-amps); fast threshold section (1 kHz, spike-latch input on chip) | 8 | 3 | 1 | 1 | 23 | 3 | 2 | 4 | 3 | 1 | 0.152 W | fits |

- chip F clocks: 125.0 Hz = 16 MHz / (500 x 256), 1000.0 Hz = 16 MHz / (500 x 32), 8000.0 Hz = 16 MHz / (500 x 4), 32000.0 Hz = 16 MHz / (1 x 500) (4 clocks, exact from ACLK; SYS [1, 500])
- chip S clocks: 1000.0 Hz = 16 MHz / (50 x 320), 2461.5 Hz = 16 MHz / (50 x 130), 32000.0 Hz = 16 MHz / (50 x 10) (3 clocks, exact from ACLK; SYS [50])
- soma current input ratio realised / wanted 0.9999 (folded into the weights); gate LUT scale 3.13, transfer error 0.042; threshold alpha 0.4723, beta 0.0278, rest offset -0.1496
- spike units (want / code): fast 0.6667 / 0.6875, slow 0.0833 / 0.0870; DAC full scales exc 13.39, inh 8.51
- weights wanted (stage 1: ampa, nmda, gaba, stage 2; stage 2: fast, slow, constant): 0.19695, 1.87508, -0.18184, 0.09327, -0.65446, -0.13413, 0.01141
- realised: 0.19697, 1.87500, -0.18182, 0.09326, -0.65445, -0.13415, 0.01143
- violations: soma: u range 33.21 below the 39.61 needed

### fused/mg-block/engine-soma/charge-matched

| Chip | Blocks | Op-amps | Comparators | SARs | LUTs | Caps (est.) | Analogue I/O | Digital lines | I/O cells | Clocks | SYS prescalers | Power | Over |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| F (front end) | AMPA, NMDA, GABA sections; NMDA gate: TransferFunction (SAR + LUT) on V, Multiplier on the NMDA output; slow homeostasis section (125 Hz, spike count on 3 digital lines); two summing stages (ampa, nmda, gaba, stage 2; fast, slow, constant) | 8 | 1 | 2 | 1 | 28 | 5 | 3 | 7 | 4 | 2 | 0.152 W | fits |
| S (soma) | soma lut-split (4 op-amps); fast threshold section (1 kHz, spike-latch input on chip) | 5 | 1 | 1 | 1 | 15 | 3 | 2 | 4 | 3 | 1 | 0.101 W | fits |

- chip F clocks: 125.0 Hz = 16 MHz / (500 x 256), 1000.0 Hz = 16 MHz / (500 x 32), 8000.0 Hz = 16 MHz / (500 x 4), 32000.0 Hz = 16 MHz / (1 x 500) (4 clocks, exact from ACLK; SYS [1, 500])
- chip S clocks: 1000.0 Hz = 16 MHz / (50 x 320), 2461.5 Hz = 16 MHz / (50 x 130), 32000.0 Hz = 16 MHz / (50 x 10) (3 clocks, exact from ACLK; SYS [50])
- soma current input ratio realised / wanted 0.9999 (folded into the weights); gate LUT scale 3.13, transfer error 0.042; threshold alpha 0.4723, beta 0.0278, rest offset -0.1496
- spike units (want / code): fast 0.6667 / 0.6875, slow 0.0833 / 0.0870; DAC full scales exc 13.39, inh 8.51
- weights wanted (stage 1: ampa, nmda, gaba, stage 2; stage 2: fast, slow, constant): 0.19695, 1.87508, -0.18184, 0.09327, -0.65446, -0.13413, 0.01141
- realised: 0.19697, 1.87500, -0.18182, 0.09326, -0.65445, -0.13415, 0.01143
- violations: soma: u range 33.21 below the 39.61 needed

## 4. End-to-end verdicts

Functional: spikes against the engine's composed neuron at dt = 1 ms; biological: against the converged composition. The soma harness's metrics and limits (F-I, first ISI, latency, adaptation, bursts, rheobase on the ramp, coincidence on noise, volley responses, rebound, u at a rail). Every stimulus starts after a 1000 ms pre-roll at rest. A ratio is the metric over its limit (pass at 1 or below). Ideal runs and diagnostics use one instance.

### legacy-gate chain

Volley threshold 7.06 (summed weight over 2 ms). The engine's threshold clamp acts on 0.000 % (upper) and 0.000 % (lower) of held-out steps.

| Design | Run | Functional | Biological | Worst func / bio | Over the limit, worst instance: functional | biological | Rails: sections / sums / DACs |
|---|---|---|---|---|---|---|---|
| engine composed | references only: the engine's composed neuron against the converged composition (biological limits) | n/a | 0/1 | n/a / 2.06 | n/a | adaptation 2.06, coincidence 1.84 | 0.0000 / 0.0000 / 0.0000 |
| soma part: lut-split-pwl/chip-reset/timed-refractory/bio-tuned | the soma design alone, the engine's synaptic current and the threshold offset written by the boundary (host form), scored against the soma's own references on that current | 0/8 | 5/8 | 3.96 / 2.66 | F-I 1.60, adaptation 3.96, coincidence 2.31 | adaptation 2.66 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/charge-matched | full device | 0/8 | 0/8 | 3.17 / 2.79 | adaptation 3.17, coincidence 2.65 | adaptation 2.79, coincidence 1.21 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/charge-matched | chip F ideal | 0/8 | 3/8 | 3.97 / 2.81 | adaptation 3.97 | adaptation 2.81, coincidence 1.01 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/charge-matched | chip S ideal | 0/8 | 0/8 | 4.28 / 2.81 | adaptation 4.28, coincidence 2.50 | adaptation 2.81 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/charge-matched | both chips ideal (design floor) | 0/1 | 1/1 | 3.17 / 0.69 | adaptation 3.17, coincidence 1.87 | none | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/charge-matched | both chips ideal, receptor filters replaced by the engine's step-held current (diagnostic) | 0/1 | 1/1 | 4.35 / 0.69 | F-I 1.60, adaptation 4.35, coincidence 2.01 | none | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/charge-matched | both chips ideal, separate excitatory and inhibitory pools at the boundary (biology's form, not the references') | 0/1 | 0/1 | 6.42 / 4.63 | first ISI 6.42, adaptation 5.36, coincidence 2.79 | first ISI 4.63, adaptation 2.83, coincidence 1.69 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/step-sampled | full device | 0/8 | 3/8 | 4.35 / 2.77 | adaptation 4.35, coincidence 1.87 | adaptation 2.77 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/bio-soma/step-sampled | both chips ideal (design floor) | 0/1 | 0/1 | 2.73 / 1.83 | adaptation 2.73, coincidence 2.01 | adaptation 1.83 | 0.0000 / 0.0000 / 0.0000 |
| soma part: lut-split/chip-reset/engine-tuned | the soma design alone, the engine's synaptic current and the threshold offset written by the boundary (host form), scored against the soma's own references on that current | 0/8 | 0/8 | 4.35 / 3.13 | adaptation 4.35 | F-I 1.11, adaptation 1.43, coincidence 3.13 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/charge-matched | full device | 0/8 | 0/8 | 3.97 / 3.33 | F-I 1.50, adaptation 3.97, coincidence 1.27 | adaptation 2.22, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/charge-matched | chip F ideal | 0/8 | 0/8 | 3.58 / 3.33 | F-I 1.50, adaptation 3.58 | adaptation 2.03, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/charge-matched | chip S ideal | 0/8 | 0/8 | 6.53 / 4.74 | F-I 1.50, first ISI 6.53, latency 1.34, adaptation 5.43, coincidence 2.88 | first ISI 4.74, latency 1.08, adaptation 2.89, coincidence 3.13 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/charge-matched | both chips ideal (design floor) | 0/1 | 0/1 | 2.31 / 3.23 | F-I 1.50, adaptation 2.31 | adaptation 2.24, coincidence 3.23 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/charge-matched | both chips ideal, receptor filters replaced by the engine's step-held current (diagnostic) | 0/1 | 0/1 | 3.97 / 3.03 | adaptation 3.97 | adaptation 1.55, coincidence 3.03 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/charge-matched | both chips ideal, separate excitatory and inhibitory pools at the boundary (biology's form, not the references') | 0/1 | 0/1 | 6.32 / 4.61 | F-I 1.50, first ISI 6.32, latency 1.24, adaptation 5.39, coincidence 2.94 | first ISI 4.61, adaptation 2.89, coincidence 3.24 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/step-sampled | full device | 0/8 | 0/8 | 3.97 / 3.33 | F-I 1.50, adaptation 3.97 | coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/legacy-gate/engine-soma/step-sampled | both chips ideal (design floor) | 0/1 | 0/1 | 2.31 / 3.23 | F-I 2.00, adaptation 2.31 | adaptation 2.21, coincidence 3.23 | 0.0000 / 0.0000 / 0.0000 |

### mg-block chain

Volley threshold 6.52 (summed weight over 2 ms). The engine's threshold clamp acts on 0.000 % (upper) and 0.000 % (lower) of held-out steps.

| Design | Run | Functional | Biological | Worst func / bio | Over the limit, worst instance: functional | biological | Rails: sections / sums / DACs |
|---|---|---|---|---|---|---|---|
| engine composed | references only: the engine's composed neuron against the converged composition (biological limits) | n/a | 0/1 | n/a / 1.77 | n/a | adaptation 1.44, coincidence 1.77 | 0.0000 / 0.0000 / 0.0000 |
| soma part: lut-split-pwl/chip-reset/timed-refractory/bio-tuned | the soma design alone, the engine's synaptic current and the threshold offset written by the boundary (host form), scored against the soma's own references on that current | 0/8 | 7/8 | 16.98 / 7.87 | F-I 1.54, adaptation 16.98 | adaptation 7.87 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | full device | 0/8 | 0/8 | 18.27 / 9.93 | F-I 2.05, adaptation 18.27, bursts 2.59, coincidence 2.63 | adaptation 9.93, coincidence 1.95 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | chip F ideal | 0/8 | 0/8 | 18.27 / 9.89 | F-I 2.56, adaptation 18.27, bursts 2.29, coincidence 2.50 | adaptation 9.89, coincidence 1.69 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | chip S ideal | 0/8 | 0/8 | 13.42 / 7.22 | F-I 2.56, adaptation 13.42, bursts 2.53, coincidence 1.75 | adaptation 7.22, coincidence 2.05 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | both chips ideal (design floor) | 0/1 | 0/1 | 12.25 / 6.47 | F-I 2.05, adaptation 12.25, bursts 2.12, coincidence 1.75 | adaptation 6.47, coincidence 2.05 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | both chips ideal, receptor filters replaced by the engine's step-held current (diagnostic) | 0/1 | 0/1 | 16.98 / 9.63 | F-I 1.54, adaptation 16.98 | adaptation 9.63, coincidence 1.26 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | both chips ideal, separate excitatory and inhibitory pools at the boundary (biology's form, not the references') | 0/1 | 0/1 | 10.44 / 5.90 | F-I 3.08, first ISI 4.64, adaptation 10.44, bursts 2.69, coincidence 2.89 | first ISI 3.56, adaptation 5.90, coincidence 2.03 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/charge-matched | full device, Mg2+ block following V continuously instead of per step | 0/8 | 3/8 | 4.16 / 2.97 | F-I 1.54, adaptation 4.16, coincidence 1.88 | adaptation 2.97, coincidence 1.20 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/step-sampled | full device | 0/8 | 0/8 | 13.33 / 7.32 | F-I 2.56, adaptation 13.33, bursts 2.29, coincidence 2.40 | adaptation 7.32 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/bio-soma/step-sampled | both chips ideal (design floor) | 0/1 | 0/1 | 12.25 / 6.69 | F-I 2.56, adaptation 12.25, bursts 2.76, coincidence 1.62 | adaptation 6.69, coincidence 1.97 | 0.0000 / 0.0000 / 0.0000 |
| soma part: lut-split/chip-reset/engine-tuned | the soma design alone, the engine's synaptic current and the threshold offset written by the boundary (host form), scored against the soma's own references on that current | 0/8 | 0/8 | 9.33 / 8.08 | adaptation 9.33, coincidence 2.60 | adaptation 8.08, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | full device | 0/8 | 0/8 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.19, adaptation 10.75, coincidence 5.00 | F-I 9.62, first ISI 231.09, adaptation 6.11, bursts 1.11, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | chip F ideal | 0/8 | 0/8 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.19, adaptation 9.04, coincidence 5.00 | F-I 9.62, first ISI 231.09, adaptation 5.26, bursts 1.11, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | chip S ideal | 0/8 | 0/8 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.19, adaptation 10.49, coincidence 5.00 | F-I 9.62, first ISI 231.09, adaptation 5.98, bursts 1.11, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | both chips ideal (design floor) | 0/1 | 0/1 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.19, adaptation 9.30, coincidence 5.00 | F-I 9.62, first ISI 231.09, adaptation 5.39, bursts 1.11, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | both chips ideal, receptor filters replaced by the engine's step-held current (diagnostic) | 0/1 | 0/1 | 9.33 / 5.69 | adaptation 9.33, coincidence 2.37 | F-I 1.16, adaptation 5.69, coincidence 2.90 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | both chips ideal, separate excitatory and inhibitory pools at the boundary (biology's form, not the references') | 0/1 | 0/1 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.58, adaptation 12.44, coincidence 5.00 | F-I 9.62, first ISI 231.09, latency 1.00, adaptation 6.96, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/charge-matched | full device, Mg2+ block following V continuously instead of per step | 0/8 | 0/8 | 296.06 / 231.09 | F-I 19.49, first ISI 296.06, latency 1.19, coincidence 5.00 | F-I 9.77, first ISI 231.09, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/step-sampled | full device | 0/8 | 0/8 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.19, adaptation 4.67, coincidence 5.00 | F-I 9.62, first ISI 231.09, adaptation 3.08, bursts 1.11, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |
| fused/mg-block/engine-soma/step-sampled | both chips ideal (design floor) | 0/1 | 0/1 | 296.06 / 231.09 | F-I 19.23, first ISI 296.06, latency 1.19, adaptation 10.64, coincidence 5.00 | F-I 9.62, first ISI 231.09, adaptation 6.06, bursts 1.11, coincidence 3.33 | 0.0000 / 0.0000 / 0.0000 |

## 5. Synapses

| Device | Weight store | Chips by synapses | Chips by neurons | Binding |
|---|---|---|---|---|
| AN231E04 | none on the chip that holds a value: an SC capacitor forgets a held weight within about 3.8 s (triplet harness, PR #115 †: not rechecked here). Weights stay digital at the boundary (sequencer memory, 1e14-1e15 x 16 bits ASSUMED: 0.2-2 PB) | none on chip | 1.7e11 | neurons (2 chips each); per-synapse STP on chip would need 3.3e13-3.3e14 chips (time-multiplex study) |
| RASP 3.0-class FG FPAA | floating gates, non-volatile: 600000 FG parameters per chip (cited) | 1.7e8-1.7e9 | 2.2e10 | neurons (analogue pins for off-chip capacitors at biological time, and CABs), by 13-130x over synapses |

RASP 3.0-class notes:

- per neuron at biological time: synaptic filter 6.5 CABs and 3 off-chip capacitors, adaptive threshold 4.67 CABs and 2, soma 10.67 CABs: 21.84 CABs and 5 analogue pins, so 4 neurons per chip
- the subthreshold soma (conductance-based) fails both verdicts even on an ideal chip (design floor 15): the fused chain has no passing soma on this device class, so its end-to-end verdict fails by construction and was not simulated
- FG reprogramming takes 0.5 s per targeted device (ASSUMED): synaptic weights cannot follow plasticity at biological rates by reprogramming
- bias power at 10 nA per OTA and 2.5 V: 1.64 uW per neuron; the on-chip processor (10 mW per chip, ASSUMED) dominates

## 6. Bill of materials (86.1e9 neurons, +- 9.4 %)

| Architecture | Chips | Power | Boundary conversions/s | Status |
|---|---|---|---|---|
| time-multiplex study: one kernel instance per chip (baseline) | 5.2e11 | 30.5 GW | 1.4e15 | from docs/ames/time-multiplex.md (30-31 GW) |
| time-multiplex study: packing, K = 1 | 3.4e11 | 28.0 GW | 1.4e15 | from docs/ames/time-multiplex.md (27-29 GW) |
| time-multiplex study: timed sequencer, causal multiplexing | 2.7e11 | 19.0 GW | 1.4e15 | from docs/ames/time-multiplex.md |
| time-multiplex study: 10 ms batches (not causal) | 1.5e10 | 1.8 GW | 1.4e15 | from docs/ames/time-multiplex.md |
| fused core chain on AN231E04 (this study): 2 chips per neuron | 1.7e11 | 26.3 GW | 1.7e14 | SIMULATED core chain (filters, gate, threshold, soma), no active dendrite or STP; best end to end on the full device: functional 0/8, biological 3/8 |
| full chain on AN231E04 with active dendrite and STP: at least 3 chips per neuron | 2.6e11 | 39.4 GW | 1.7e14 | estimate, not simulated: a third LUT (active-dendrite trigger) and the op-amp count (16 used) force a third chip |
| fused chain on a RASP 3.0-class FG FPAA: 4 neurons per chip (CABs and pins) | 2.2e10 | 215.4 MW | 1.7e14 | bound only: no subthreshold soma passes (the harness's conductance-based soma fails even on an ideal chip), so no fused chain was simulated |

### Derived purpose-built analogue chip (a requirement, not a design)

| Chips | Neurons per chip | Synapses per chip | Spikes out per chip per s | Synaptic events in per chip per s | AER bits out per chip per s (F = k) | State capacitance per neuron at 1 / 10 / 100 pA | Capacitor area per chip (mm2) at 1 / 10 / 100 pA | Bias power per chip at 1 / 10 / 100 pA | Bias power, whole brain |
|---|---|---|---|---|---|---|---|---|---|
| 1.0e6 | 8.6e4 | 1.0e8-1.0e9 | 8610-8.6e5 | 1.0e7-1.0e10 | 3.7e8-3.7e11 | 104 pF / 1038 pF / 10384 pF | 890-1800 / 8900-1.8e4 / 8.9e4-1.8e5 | 14.1 uW / 141.0 uW / 1.4 mW | 14.1 W / 141.0 W / 1.4 kW |
| 1.0e7 | 8610 | 1.0e7-1.0e8 | 861-8.6e4 | 1.0e6-1.0e9 | 3.7e7-3.7e10 | 104 pF / 1038 pF / 10384 pF | 89-180 / 890-1800 / 8900-1.8e4 | 1.4 uW / 14.1 uW / 141.0 uW | 14.1 W / 141.0 W / 1.4 kW |

Capacitance from the engine's state time constants (AMPA 5 ms, NMDA 100 ms, GABA 10 ms, threshold offset 200 ms, homeostatic rate 2000 ms, recovery u (1/a) 50 ms, dendritic calcium 120 ms, dendritic plateau 350 ms, STP recovery 800 ms, STP facilitation 200 ms), tau = C U_T / (kappa I) with kappa 0.7 and U_T 25.85 mV. MOS capacitance density 5-10 fF/um2 (ASSUMED †): 1 pF is 100-200 um2; one reticle is about 858 mm2 (ASSUMED †). Bias power: 65.5 OTAs per neuron (the RASP mapping: 21.84 CABs x 3) at 2.5 V, signal and AER power not counted.

The state capacitors alone, for the whole brain, fill this many full-reticle dies: 1 pA: 1.0e6-2.1e6 dies; 10 pA: 1.0e7-2.1e7 dies; 100 pA: 1.0e8-2.1e8 dies. With dies no larger than one reticle, fewer chips than that cannot hold the engine's time constants at that bias.

## ASSUMED

- boundary timing: timed sequencer (ASSUMED) (an FPGA or MCU per chip that clocks DAC writes, ADC reads and update frames itself: 1 us latency, 50 ns jitter, 5 us per parameter update (the datasheet's 'a few us', AN309), 1e5 frames/s, 1 MS/s converters (all ASSUMED))
- the boundary sums each step's incoming weighted events into one excitatory and one inhibitory value (the Runner's signed sum, rectified) and writes them through two 12-bit DACs (the synaptic-filter design's input DACs) once per step, phase-locked to the CAB clocks
- analogue links between chips: one output cell into one input cell, with a capacitor-ratio gain error (0.1 % 1-sigma) and an auto-nulled offset (250 uV 1-sigma), no added noise
- summing stages: capacitor-ratio weights (8-bit codes, best ratio p/q with p, q <= 255), each with 0.1 % mismatch and one op-amp offset; at most four inputs per op-amp, so two stages
- the TransferFunction CAM (8-bit SAR + LUT) reads the membrane potential through the link; the Multiplier CAM multiplies by the LUT value; both as the NMDA-gate harness models them
- the soma comparator latches a spike, which switches a reference charge into the fast threshold section at its next 1 kHz tick and clears; the boundary counts spikes per 8 ms block onto three digital lines (binary-weighted input capacitors of the slow section)
- adaptive-threshold sections sized with headroom 1.5 over the training suite's spike-train maxima; the integer input code per spike is compensated in the summing weight
- the threshold offset's rest value (the homeostatic set-point's steady state) enters as a constant reference into the threshold summing stage, which is gain-staged to its full range and weighted back into the current stage; the engine's start-up transient of that offset (from 0 to its rest value over 200 ms) is not realisable (it needs a DC input of about 1:630 of a spike's charge into the fast section), so every stimulus, reference and design starts after a 1 s pre-roll at rest
- the NMDA gate's SAR samples the membrane potential once per step at the step's start and holds the LUT value for the step, as the engine and the converged composition hold the gate (conversion phase ASSUMED controllable); one ablation lets the Mg2+ block follow V continuously
- the soma's timed refractory release, its u-kick gating and the step counter for counted refractoriness are boundary-sequencer functions (digital)
- capacitor counts per chip are estimates (2 per integrator plus 1 per input, 1 per summing stage plus 1 per input, the device model's LUT, PWL and Multiplier counts)
- power counts the AN231E04s only (3.3 V x (4.6 mA + 5.2 mA per op-amp)); not the sequencers, DACs or memory
- synapses 1e14-1e15 (the time-multiplex range †: e.g. Tang et al. 2001 for neocortex, Drachman 2005; not rechecked); mean rates 0.1-10 Hz

## Open items

- active dendrite and STP are not in the simulated chain: the active dendrite needs a third LUT (its passing on-chip design is lut-trigger) and STP has no host-free on-chip design in its harness (all passing designs compute the jump on the host)
- the engine's clamp of the threshold offset ([-2, 5]) is not realised: the parallel form has no single state to clamp, and the cascade form that could clamp at a rail needs a spike-to-threshold ratio chain of about 1:4000 that 8-bit capacitor codes cannot realise (see the clamp fractions)
- the Mg2+-block form of the chain is scored against the engine with the Mg2+ block and its converged composition, not against a conductance-based synapse model
- only the engine defaults were run (RS preset, default time constants)
- the soma designs were tuned on the soma harness's smooth current suite; on synaptic (Poisson) current they fail adaptation and coincidence even alone (the soma-part rows), so the soma harness's verdicts do not cover synaptic input
- both soma designs' u range (the harness genome's headroom) is short of what this suite needs; the violation is listed with each design and u at a rail is scored
- the engine-tuned soma's f(V) is flat (about 4) above -40 mV, where the engine's 1 ms Euler step never lingers; with the Mg2+ block, whose current reverses above 0 mV, the fused chain locks at about +10 mV after its first spike
- the Mg2+-block chain holds the gate for a step at the membrane potential the step starts from, as both references do; when that sample catches a spike's upstroke the held gate is far from its value over the rest of the step, so small timing differences between chain and reference are amplified (the continuous-gate ablation does better on the full device than the per-step design does at its floor)
- the derived chip spec is a requirement, not a design: no circuit at that density was simulated
- the weight-retention figure for the AN231E04 (about 3.8 s) is from the triplet harness (PR #115) and was not rechecked here

## Proposed changes (for the user to decide)

No existing verdict, metric, threshold or engine behaviour was changed.

1. separate excitatory and inhibitory receptor pools in the Runner (sum excitatory and inhibitory weights separately instead of rectifying the signed net), as in biology; the fused boundary would then carry the two sums as they are
2. score the synaptic filter's biological verdict on the charge the soma integrates in continuous time, not only on the step-sampled readout, wherever the filter feeds an on-chip soma
3. a composed-neuron verdict in the kernel harnesses: compose each passing kernel with its neighbours on the neuron and require the end-to-end verdict, since a part's verdict does not carry over
4. a continuous-time composed reference for the biological verdict: synaptic events at their times within the step, receptor currents integrated with the membrane and the Mg2+ block following V, instead of the engine's filter value and gate held over the step
5. the soma harness's stimulus suite: add synaptic (Poisson-driven) currents and check f(V) over the whole range a composed neuron visits, up to the spike threshold

† unverified figure or citation.
