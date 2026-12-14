# Triplet metaplasticity, synaptic scaling and Dale's principle on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_triplet.rs`, which reuses the synaptic-filter and STP section simulators. Three inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`); `FilterBilinear` low-pass sections on their own down to a 62.7 Hz CAB clock (tau up to 4.07 s, 9 Dec 2026); and the integrator leak bound (2 ± 2 Cout units × Hz). The converters and phase-locked host writes are ASSUMED. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

Long-term plasticity in the engine is pair STDP with a network-wide metaplastic gain, plus a slow maintenance pass that scales each row's summed strength and blends weights toward Dale's principle (`FpaaKernel::TripletScalingDale`, catalogue `07_triplet_scaling_dale_hybrid.okika.json`). This harness asks:

- **Engine form.** Which parts of the kernel can the AN231E04 carry closely enough to pass the functional verdict on held-out spike trains, and at what cost per chip?
- **Biology.** How far is the engine's kernel from the triplet rule that fits cortical spike-timing-dependent plasticity, from synaptic scaling and from Dale's principle, and can the chip carry the biological form?
- **Honest home.** Where is the host the right place for this kernel?

The engine kernel is not changed here. Biological forms are PROPOSED engine-fidelity items for the user to decide.

## The kernel

At every step, after the traces decay and the step's spikes are added, the Runner scales the learning rate by a network-wide gain and applies pair STDP to every plastic synapse. Every 5 ms it runs the maintenance pass:

```text
traces   x_c <- x_c d + spike_c                         d = exp(-dt / 20 ms)
         rate_c <- rate_c d_h + (1 - d_h) spike_c       d_h = exp(-dt / 2000 ms)
gain     G = clamp(1 + A_ltp <x_pre> <x_post> - A_ltd <rate>, 0.05, 5)      <.> over every cell
step     dw_i = eta G (post x_i - pre_i x_post)
         w_i  = apply_weight_delta(w_i, dw_i, 0, w_max)      (magnitude bounded, sign kept)
every 5 ms: row-sum scaling toward the target, then the Dale blend
```

| Item | Where |
|---|---|
| metaplastic gain | `triplet_eta_scale`, `src/aarnn/plasticity.rs:725`; applied at `src/runner.rs:19021` with means over every hidden and output trace |
| pair STDP | `weight_delta` (`PlasticityRule::Stdp`), `src/aarnn/plasticity.rs:147` |
| bounds, sign kept | `apply_weight_delta`, `src/aarnn/plasticity.rs:192` |
| rate EMA | `+= 1 - d_h` per spike, `src/runner.rs:12461`; `homeostasis_tau_ms` 2000 (`src/config.rs:565`) |
| scaling and Dale | `slow_maintenance_rows` with `RowScaling` and `RowDale`, `src/aarnn/maintenance.rs:370`; called at `src/runner.rs:5081` every `SLOW_MAINTENANCE_INTERVAL_MS_DEFAULT` (5 ms, `src/runner.rs:2353`) |
| human biomimicry profile | A_ltp 0.25, A_ltd 0.15, scaling 0.02 toward 1.0, Dale strictness 0.75 (`src/config.rs:2044-2055`); eta 0.002, traces 20 ms (`src/config.rs:368-377`) |
| GA ranges | A_ltp 0.05-1, A_ltd 0.03-0.8, scaling 0.002-0.12, target 0.4-2.2, Dale strictness 0.5-1 (`src/ga.rs:5233-5253`) |
| FPAA catalogue | `07_triplet_scaling_dale_hybrid.okika.json`: analogue trace integrators, a metaplastic gain cell, host-side scaling and Dale (`host_supervision_required`) |

The harness's site is three cells: an excitatory input `a`, an inhibitory input `b` and the postsynaptic cell `p`. The row holds one synapse of each sign (`w0 = [0.5, -0.5]`) and the network means of the gain run over the three cells. The reference is the engine's own functions, called step by step in the Runner's order; a test checks that the harness's kernel reproduces them.

## The biology

**Pair STDP does not explain cortical plasticity; the triplet rule does.** In layer-5 visual cortex, pairing a presynaptic spike 10 ms before a postsynaptic one potentiates only at higher pairing frequencies (from about 10-20 Hz†); at 0.1 Hz it does nothing. Post-before-pre pairings depress at low frequencies and potentiate at 50 Hz (Sjöström, Turrigiano & Nelson 2001). A pair rule cannot produce either effect: its change per pairing is the same at every frequency until the pairs overlap. Pfister & Gerstner (2006) showed that a rule with one more trace fits these data and the hippocampal triplet and quadruplet data (Wang et al. 2005):

```text
at a postsynaptic spike:  dw = +A3+ r1 o2(t - e)          r1: presynaptic trace, tau+ 16.8 ms
at a presynaptic spike:   dw = -A2- o1                    o1: postsynaptic trace, tau- 33.7 ms
                                                          o2: postsynaptic trace, tau_y 114 ms
```

The harness uses their minimal all-to-all model for visual cortex (A2+ = A3- = 0; A3+ 6.5e-3, A2- 7.1e-3), scaled so that A2- equals the engine's eta: a single post-before-pre pairing depresses by the same amount in both kernels. Potentiation needs a recent postsynaptic spike (o2), so it depends on the postsynaptic rate. For Poisson trains the rule becomes a BCM-like rule (Bienenstock, Cooper & Munro 1982): depression below a postsynaptic rate threshold, potentiation above it.

**Synaptic scaling takes hours.** Blocking activity for 48 hours scales every excitatory synapse onto a cortical neuron up by the same factor, and raising activity scales them down (Turrigiano et al. 1998); the scaling develops over hours to days (Turrigiano 2008). Within the seconds of these protocols it changes nothing.

**Dale's principle is strict.** A neuron releases the same fast transmitter at all its terminals, so its synapses keep one sign (Eccles 1976; Strata & Harvey 1999). Plasticity changes their efficacy, never their sign.

**The inhibitory synapse keeps the engine's pair rule.** Inhibitory spike-timing plasticity exists (Haas, Nowotny & Abarbanel 2006; Vogels et al. 2011) but takes other forms, and the triplet rule is fitted to excitatory synapses only. The biology here leaves the inhibitory synapse on the engine's pair rule without the network gain; a reference for inhibitory plasticity is an open item.

## Circuits

The weights are long-term state: they must persist for the life of the network. A `FilterBilinear` section's slowest pole forgets a held value within about 256 ticks, 3.8 s at the 66.7 Hz floor, so no weight can live on the chip. The gain is a reduction over every cell of the network, and the scaling and Dale blend are supervisory passes over whole rows. All of these stay on the host. The analogue candidates are the leaky traces:

| Class | On the chip | On the host | Per site |
|---|---|---|---|
| traces/engine | the three 20 ms STDP traces, one `FilterBilinear` section per cell, written with the host's spike deposits | the rate EMAs, the gain, the updates, the weights, scaling and Dale | 3 op-amps, 6 I/O cells |
| rates/engine | the three 2 s rate EMAs as decimated sections | the STDP traces and the rest | 3 op-amps, 6 I/O cells |
| traces+rates/engine | all six | the rest | 6 op-amps, 12 I/O cells |
| triplet/bio | the biology's r1 (16.8 ms), o1 (33.7 ms) and o2 (114 ms) traces | the triplet updates at spikes, the weights, the inhibitory pair rule | 3 op-amps, 6 I/O cells |

- **The sections** follow the STP harness's sections: deposits in trace units, a decimated section written once per block with the block's decay-weighted sum, and the host's bilinear completion and between-tick prediction.
- **Clocks.** Traces of 2 s or more use the slow clock; the others the fast clock. Both sit on the synaptic filter's even-divider lattice (K up to 15, 62.7 Hz floor).

Class names add the converters as `/<bits>-bit` and the host writes as `/synced` (phase-locked to the CAB clock, ASSUMED) or `/free`.

## Method

The method follows the STP and NMDA-gate harnesses.

- **Suites.** The training and held-out suites use disjoint seed namespaces and different statistics; the tests check that both are deterministic.
  - **Training:** pairings at 2, 5, 15 and 30 Hz with ±7 ms, 15 pairs each; a window at 3 Hz (±7, ±15, ±40 ms, 10 pairs); 8 Hz presynaptic Poisson trains against postsynaptic rates of 5, 15 and 30 Hz for 10 s each; a scaling probe from `[0.8, -0.6]`; 20 s of 6 Hz trains with presynaptically driven postsynaptic spikes and bursts.
  - **Held-out:** pairings at 1, 10, 20, 40 and 50 Hz with ±10 ms, 15 pairs each (the Sjöström protocol, with 1 Hz standing for 0.1 Hz: every trace has decayed between pairs at both); a window at 2 Hz (±5, ±10, ±25, ±50 ms); 10 Hz presynaptic trains against postsynaptic rates of 2, 10, 20 and 40 Hz; a scaling probe from `[0.9, -0.7]` (summed strength 1.6 against the target 1.0, 3 s of silence); 20 s of 4 Hz trains.
  - Every pairing or rate episode is followed by 2 s of rest, so each episode's weight change is read on its own.
- **Device.** Capacitor-ratio mismatch (0.1 %, 1 sigma), auto-nulled op-amp offsets, switched-capacitor noise, the measured integrator leak drawn per section, host write latency (measured) and jitter (20 µs, ASSUMED), converter quantisation and clipping at the rails.
- **Tuning.** Coordinate descent on the training suite only, against the form the class realises: the fast and slow clocks on the synaptic filter's lattice and the headroom (1.2, 1.5, 3, 6). The score is the worst metric-to-threshold ratio over 8 device instances from the training namespace; a hardware-rule violation scores worse than any realisable design, and a functional failure ranks after every pass (`FUNCTIONAL_FAIL_RANK`).
- **Verdicts.** Held-out, over 8 other device instances, from one simulation per stimulus scored twice. A design with a violation passes nothing. All thresholds are PROPOSED.
  - **Functional (against the engine):** both weights' RMS error over the engine's range on each stimulus (floored at 1 % of `w_max`), worst stimulus, at most 5 %; and no Dale violation (a weight of the wrong sign or beyond the bound).
  - **Biological (against the biology):**

    | Check | Measure | Threshold |
    |---|---|---|
    | Weights | weight NRMSE against the biology, worst stimulus | 5 % |
    | Frequency | excitatory change per pairing episode against frequency, largest difference over the biology's largest change | 5 % |
    | Window | the same for the 2 Hz STDP window | 5 % |
    | Rate | the same for the change per rate episode (the BCM-like curve) | 5 % |
    | Scaling | change of the summed strength over the scaling probe, relative to its start, against the biology's | 5 % |
    | Dale | steps with a weight of the wrong sign or beyond the bound | 0 |

## Findings

All findings are SIMULATED. Each pass count is over 8 held-out device instances; the worst metric-to-threshold ratio is in brackets (below 1 passes). "Per chip" counts three-cell sites.

| Design | Clock (Hz) | Functional (vs engine) | Biological (vs biology) | Per chip | Op-amps, I/O cells |
|---|---|---|---|---|---|
| traces/engine/16-bit/synced | 83.3 | 8/8 (0.11) | 0/8 | 1 | 3, 6 |
| traces/engine/12-bit/synced | 66.7 | 8/8 (0.16) | 0/8 | 1 | 3, 6 |
| traces/engine/16-bit/free | 8000 | 7/8 (1.23) | 0/8 | 1 | 3, 6 |
| rates/engine/16-bit/synced | 125 | 8/8 (0.00) | 0/8 | 1 | 3, 6 |
| traces+rates/engine/16-bit/synced | 1000, 66.7 | 0/8 (violation) | 0/8 | 0 | 6, 12 |
| triplet/bio/16-bit/synced | 250 | 0/8 (84.4) | 8/8 (0.25) | 1 | 3, 6 |
| triplet/bio/12-bit/synced | 66.7 | 0/8 (84.9) | 8/8 (0.18) | 1 | 3, 6 |

### 1. The traces fit on the chip, but the host is the honest home for the whole kernel

- **The weights cannot live on the chip.** They must hold for the life of the network; the slowest pole the codes reach forgets within about 3.8 s.
- **The gain needs every cell.** It is a mean over every trace of the network, so on the chip it would need every cell's trace on one chip. On the host it is a running sum.
- **The scaling and the Dale blend are passes over whole rows** every 5 ms: supervisory, digital, on the host.
- **The engine's traces pass, but the host does most of the work.** `traces/engine` passes the functional verdict 8/8 at 16 bits (weight NRMSE 0.53 %, worst ratio 0.11) and at 12 bits (0.16). The tuner chose 83.3 Hz and 66.7 Hz: one tick every 12 or 15 engine steps, near the 62.7 Hz floor. Between ticks the host predicts each 20 ms trace from its own spike deposits, so most of what the kernel reads is the host's own arithmetic; the chip corrects the prediction once per tick. On the host each trace is one multiply-add per step; on the chip each section needs its own DAC writes and ADC reads through external converters (the Pi.Ka has no ADC path).
- **Free-running writes fail.** Without a phase lock the tuner falls back to 8 kHz with a 1-unit output capacitor: 7/8 at the default (worst 1.23), 5/8 at the GA's gain corner (1.54).
- **The rate EMAs do not matter to the engine.** `rates/engine` scores 0.00: the EMAs reach the kernel only through `A_ltd <rate>`, and at these rates (0.002 to 0.04 spikes per step) that moves the gain by well under 1 %. This says the engine hardly reads its 2 s trace, not that the chip holds one well.
- **Both trace sets on one chip do not fit.** Six sections need 12 analogue I/O cells against the chip's 7.

### 2. The engine's plasticity is pair STDP: it cannot produce the frequency dependence

Excitatory weight change per pairing episode (15 pairs, ±10 ms), digital, before any hardware:

| Pairing (Hz) | +10 ms, biology | +10 ms, engine | -10 ms, biology | -10 ms, engine |
|---|---|---|---|---|
| 1 | 0.00000 | +0.00974 | -0.02230 | -0.00975 |
| 10 | +0.00754 | +0.00966 | -0.02334 | -0.00967 |
| 20 | +0.01273 | +0.00857 | -0.02433 | -0.00860 |
| 40 | +0.02166 | +0.00415 | -0.00033 | -0.00416 |
| 50 | +0.02724 | +0.00116 | +0.02342 | -0.00116 |

- **The biology reproduces the cortical data.** Pre-before-post does nothing at 1 Hz and potentiates more as the frequency rises; post-before-pre depresses at low frequencies and potentiates at 50 Hz.
- **The engine does the opposite.** Pre-before-post always potentiates and post-before-pre always depresses, and both shrink at high frequency, where each pair overlaps its neighbours (at 50 Hz a +10 ms pair is also a -10 ms pair with the next spike). Frequency error 95.7 % against the 5 % threshold.
- **The gain cannot fix it.** It multiplies eta for potentiation and depression alike, so it changes the size of a change but never its sign. At the GA's corner (A_ltp 1.0, A_ltd 0.8; `summary-ltp-1.0-ltd-0.8.md`) the engine's changes grow by up to about half and keep every sign (frequency error 94.2 %).
- **The STDP window.** At 2 Hz the biology barely potentiates (+0.00015 at +5 ms: the 114 ms trace has decayed between pairs 500 ms apart) and depresses over a wider window; the engine's window is symmetric (±0.0088 at ±5 ms). Window error 50 %.
- **Rate dependence.** Against 10 Hz presynaptic trains for 10 s, the biology is BCM-like: -0.012 at a postsynaptic 2 Hz, -0.034 at 10 Hz, +0.003 at 20 Hz and +0.29 at 40 Hz. The engine gives +0.0005, -0.0009, -0.008 and -0.004: no threshold and no potentiation at high rates. Rate error 101 %.

### 3. The engine's scaling is about a million times faster than synaptic scaling

In 3 s of silence the engine pulls a row with summed strength 1.6 to its target 1.0 (-37.5 %); synaptic scaling would change nothing in 3 s. Each step moves the row sum a fraction `strength` of the way to the target (`row_scaling_factor_over`), so the time constant is `dt / strength`: 50 ms at the human profile's 0.02, 0.5 s at the GA's slowest 0.002 (`summary-scaling-0.002.md`, where the probe still ends at -37.4 %). Synaptic scaling develops over hours to days (Turrigiano 2008).

- **It acts as a row normalisation.** When one synapse potentiates, the pass shrinks every synapse of the row within tens of milliseconds. At 10 Hz the engine's +10 ms change is 0.0097 at the default strength and 0.0124 at 0.002: about a fifth of each change is redistributed before it is read 100 ms later.
- **It scales both signs together.** The row sum includes the inhibitory synapse's magnitude. In cortex, activity blockade scales excitatory inputs up and inhibitory inputs down (Kilman, van Rossum & Turrigiano 2002†).
- **The weight NRMSE against the biology (3332 %)** is bound by this probe. Without it, the worst stimulus is the random trains (198 %), then the window (85 %).

### 4. Dale's principle holds in both

No design, and neither reference, produced a weight of the wrong sign or beyond the bound. `apply_weight_delta` keeps each synapse's sign, so the engine's Dale blend (strictness 0.75) has nothing to correct here; a strict blend (1.0) would cost nothing and change nothing in these protocols.

### 5. The chip carries the biological traces

`triplet/bio` puts r1 (16.8 ms), o1 (33.7 ms) and o2 (114 ms) on `FilterBilinear` sections and passes the biological verdict 8/8 at 16 bits (worst ratio 0.25; the frequency curve binds at 1.27 %) and at 12 bits (0.18; 0.89 %). The 16-bit tuning chose 250 Hz (4 steps per tick, headroom 6); the 12-bit tuning 66.7 Hz (15 steps per tick, headroom 1.2). The verdicts are the same at the GA's gain corner and slow-scaling corner: the biological reference does not use the engine's gain or scaling.

The same honest-home argument applies: on the host the three traces are three multiply-adds per step. The chip earns its place when the spikes are generated on the chip, so that the traces live next to the neurons that drive them.

## Recommended designs

**For the engine as it stands: the host.** The weights, gain, scaling and Dale are host work in any design, and the traces cost one multiply-add each. If the traces must be on the chip, `traces/engine/12-bit/synced` passes the functional verdict 8/8 (worst ratio 0.16) at one site per chip.

**For the biology (PROPOSED, the user's decision): `triplet/bio/12-bit/synced`, with the updates and weights on the host.**

| Item | r1 (16.8 ms) | o1 (33.7 ms) | o2 (114 ms) |
|---|---|---|---|
| Section clock | 66.7 Hz (SYS divider 480, CAB divider 500; one tick per 15 steps) | the same | the same |
| Codes | Cin 255, Cint 129, Cout 186 | Cin 255, Cint 223, Cout 125 | Cin 138, Cint 242, Cout 34 |
| Step decay (biology / codes) | 0.942213 / 0.942213 | 0.970762 / 0.970762 | 0.991266 / 0.991267 |

- **Headroom** 1.2 times the training range.
- **Converters:** 12-bit DAC and ADC (ASSUMED external); host writes phase-locked to the CAB clock (ASSUMED).
- **Host:** the triplet updates at spikes (A3+ r1 o2 at a postsynaptic spike, A2- o1 at a presynaptic one), the bounds, the weights and the inhibitory pair rule; bilinear completion and prediction.
- **Verdicts:** biological 8/8 (worst ratio 0.18); functional 0/8 by design. One site per chip (analogue I/O cells).

Any hardware layout for these sections is undecoded beyond the measured `FilterBilinear` section on its own; a hardware window must keep at most one decoded byte off the validated design at a time. No hardware action was taken.

## Proposed engine-fidelity items (for the user to decide)

The engine kernel is unchanged. Three changes are proposed:

1. **The triplet rule per synapse.** Add a slow postsynaptic trace (o2, about 114 ms) per cell, and replace pair STDP and the network gain with:

   ```text
   at a postsynaptic spike:  dw = +A3+ r1 o2(t - e)
   at a presynaptic spike:   dw = -A2- o1
   ```

   - **Restores:** the frequency dependence of cortical STDP, and a BCM-like rate threshold, from spike timing alone.
   - **Costs:** one more trace per cell and one multiply per update; the network-wide reduction for the gain is no longer needed. On the AN231E04 it fits as `triplet/bio` does.
   - **Changes:** isolated pre-before-post pairings at low rates no longer potentiate; potentiation needs postsynaptic bursts or high rates. Tuned networks would need retuning. Pfister & Gerstner's homeostatic variant, with A2- scaled by the cell's mean rate, would replace the network gain with a per-cell sliding threshold.

2. **Scaling on its own timescale.** Make the scaling time constant hours (a per-step strength of the order of `dt / tau_scaling`), and scale excitatory and inhibitory inputs separately.
   - **Restores:** learned changes stay where learning put them; scaling no longer redistributes each change within tens of milliseconds.
   - **Changes:** fast stability must come from elsewhere (inhibition, the rate homeostat). Short runs would see no scaling at all. This is a large behavioural change and needs long-run tests.

3. **A strict Dale's principle.** Strictness 1.0 costs nothing and changes nothing in these protocols, because the update already keeps signs.

## Limits

- **Site size.** Three cells; the gain's network means run over these three. In a large network the means are smoother, but the gain still cannot change a sign.
- **One biological fit.** The minimal all-to-all model for visual cortex. The full model (A2+, A3-), the nearest-spike variant and the hippocampal fit were not run; each predicts somewhat different curves.
- **No weight dependence.** The reference has hard bounds. Measured plasticity depends on the starting weight (for example van Rossum, Bi & Turrigiano 2000†); not modelled.
- **No third factor.** Neuromodulation gates eta at 1 here. Dopamine and acetylcholine gating of plasticity is not tested.
- **Inhibitory plasticity** keeps the engine's pair rule in the biology; it is not a biological reference.
- **Scaling's time course** is not modelled. The 3 s probe shows only that the engine's scaling is far too fast; it cannot tell one hour from 48 hours.
- **Dale's principle** has known exceptions (co-release of glutamate and GABA from some neurons); the strict reference ignores them.
- **Device.** The converters and phase-locked writes are ASSUMED; leak, write latency and the section clock floor are measured. Nothing was programmed.

## Metrics are PROPOSED

Every metric and threshold here is new and PROPOSED; no existing verdict or metric definition was changed. Points for the user to decide:

- **The weight floor.** The weight NRMSE is floored at 1 % of `w_max`, so a stimulus with no change in the target (the scaling probe in the biology) scores the design's change over 0.01.
- **The curves.** The frequency, window and rate errors are the largest difference over the biology's largest change on the curve.
- **The scaling probe.** Three seconds of silence from a summed strength of 1.6; the biology's change is zero by assumption.
- **Combined ratio in the digest.** The digest's per-instance ratio is the larger of the functional ratio against the engine and the biological ratio against the biology. No design passes both: the engine-form designs carry 666 (the scaling probe), the biological designs about 84. The pass counts are the verdicts.

## Open items

- **Hardware.** Nothing was programmed or measured for this kernel. The trace sections are the decoded type and the only HIL path: one at a time on a spare CAB of a primary design that already holds a `FilterBilinear` section, programmed by the operator. A hardware window must keep at most one decoded byte off the validated design.
- **On-chip neurons.** The chip pays for the traces only when the spikes are generated on it; no bio-faithful on-chip neuron exists yet ([gap-assessment.md](gap-assessment.md)).
- **Corners.** The GA's gain corner (A_ltp 1.0, A_ltd 0.8) and slowest scaling (0.002) were run. The scaling-target and Dale-strictness corners were not.
- **References.** Inhibitory STDP, weight dependence, the hippocampal triplet fit and a scaling time course are possible further references.

## References

Numerical values marked † were taken from the cited papers as recalled and were not re-checked against the source text in this work. The triplet parameters (Pfister & Gerstner 2006, Table 4, visual cortex, minimal all-to-all: tau+ 16.8 ms, tau- 33.7 ms, tau_y 114 ms, A3+ 6.5e-3, A2- 7.1e-3) are also marked †.

- Bienenstock EL, Cooper LN, Munro PW (1982). Theory for the development of neuron selectivity: orientation specificity and binocular interaction in visual cortex. *J Neurosci* 2:32-48.
- Eccles JC (1976). From electrical to chemical transmission in the central nervous system. *Notes Rec R Soc Lond* 30:219-230.
- Haas JS, Nowotny T, Abarbanel HDI (2006). Spike-timing-dependent plasticity of inhibitory synapses in the entorhinal cortex. *J Neurophysiol* 96:3305-3313.
- Kilman V, van Rossum MCW, Turrigiano GG (2002). Activity deprivation reduces miniature IPSC amplitude by decreasing the number of postsynaptic GABA-A receptors clustered at neocortical synapses. *J Neurosci* 22:1328-1337.
- Pfister J-P, Gerstner W (2006). Triplets of spikes in a model of spike timing-dependent plasticity. *J Neurosci* 26:9673-9682.
- Sjöström PJ, Turrigiano GG, Nelson SB (2001). Rate, timing, and cooperativity jointly determine cortical synaptic plasticity. *Neuron* 32:1149-1164.
- Strata P, Harvey R (1999). Dale's principle. *Brain Res Bull* 50:349-350.
- Turrigiano GG, Leslie KR, Desai NS, Rutherford LC, Nelson SB (1998). Activity-dependent scaling of quantal amplitude in neocortical neurons. *Nature* 391:892-896.
- Turrigiano GG (2008). The self-tuning neuron: synaptic scaling of excitatory synapses. *Cell* 135:422-435.
- van Rossum MCW, Bi GQ, Turrigiano GG (2000). Stable Hebbian learning from spike timing-dependent plasticity. *J Neurosci* 20:8812-8821.
- Vogels TP, Sprekeler H, Zenke F, Clopath C, Gerstner W (2011). Inhibitory plasticity balances excitation and inhibition in sensory pathways and memory networks. *Science* 334:1569-1573.
- Wang H-X, Gerkin RC, Nauen DW, Bi G-Q (2005). Coactivation and timing-dependent integration of synaptic potentiation and depression. *Nat Neurosci* 8:187-193.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel triplet-scaling-dale --out D [--ltp-gain 0.25] [--ltd-gain 0.15] [--scaling-strength 0.02]
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8). The summaries in [results/triplet-scaling-dale-2026-12-10](results/triplet-scaling-dale-2026-12-10/) reproduce byte for byte.
- **Corners.** `--ltp-gain 1.0 --ltd-gain 0.8` gives the GA's gain corner (`summary-ltp-1.0-ltd-0.8.md`); `--scaling-strength 0.002` the slowest scaling (`summary-scaling-0.002.md`).
- **Run time.** About 75 seconds on the laptop.
- **Output.** `D/report.json`, `D/digest.json` (`ames.kernel-digest/1`, for the discovery hub) and `D/summary.md`.
