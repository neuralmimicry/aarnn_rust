# Adaptive-threshold and rate-homeostasis kernel on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_adaptive_threshold.rs`, which reuses the synaptic-filter simulator. Three inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`); `FilterBilinear` low-pass sections on their own down to a 62.7 Hz CAB clock (tau up to 4.07 s, 9 Dec 2026); and the integrator leak bound (2 ± 2 Cout units × Hz). The converters, phase-locked host writes and the SumInv stage are ASSUMED. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

Can the AN231E04 hold the engine's adaptive threshold and rate homeostasis (`FpaaKernel::AdaptiveThresholdHomeostasis`) closely enough to pass the functional and biological verdicts on held-out inputs? Those inputs include an Izhikevich neuron in the loop. The design questions are:

- what goes on the chip and what stays on the host;
- which converters are needed;
- which clocks;
- where the GA's time-constant range stops being realisable.

## The kernel

The Runner keeps two states per AARNN neuron:

- a threshold offset `thr`, which the neuron subtracts from its input current;
- a firing-rate EMA `rate`.

Each step runs in the Runner's order:

```text
decay       thr  <- thr d_thr ;  rate <- rate d_h
transition  used = clamp(thr, min, max)                 the neuron integrates I - used
            thr  = clamp(thr + inc, min, max)      if it fired,  else used
record      rate += 1 - d_h                        if it fired
            thr  += gain (rate - target)           if gain > 0
```

| Phase | Where |
|---|---|
| decay | `Runner::decay_threshold_homeostasis_phase`, `src/runner.rs:12182` (called at 13484) |
| transition | `neuron_kernels::izh_transition`, `src/neuron_kernels.rs:172-235` |
| record | `src/runner.rs:12387-12472` (rate and homeostatic term at 12465-12468) |
| enable flags | `src/runner.rs:13135-13137`: AARNN bio on, depth ≥ 2, `adaptive_threshold_enabled`, `homeostasis_gain > 0` |
| decays | `aarnn::dynamics::precalculate_decays` (`src/aarnn/dynamics.rs:149`), `d = exp(-dt / tau)` |
| defaults | `src/config.rs:531-540` |
| GA ranges | `src/ga.rs:5287` and `5293` (and the mutation at 5861 and 5885) |

- **Defaults.** Threshold tau 200 ms, increment 0.5, clamp [-2, 5], target 3 Hz (0.003 per step at dt = 1 ms), homeostasis tau 2000 ms, gain 0.25, and a 2 ms refractory period.
- **Neuron.** The Izhikevich RS neuron (a 0.02, b 0.2, c -65, d 8).
- **GA ranges.** The GA samples the threshold tau from 10 to 1000 ms and the homeostasis tau from 100 to 10 000 ms.

The reference transcribes these three phases. The closed-loop neuron transcribes `neuron_kernels::integrate`: sub-steps of at most 0.5 ms, the instability guard and the refractory count. The hand-case and engine-tracking tests check both.

Without a clamp, both states are linear in the spike train `s`:

```text
rate_k = d_h rate_{k-1} + (1 - d_h) s_k
thr_k  = d_t thr_{k-1} + inc s_k + gain (rate_k - target)
```

So the offset is a sum of two first-order responses to the spikes plus a constant drive. By partial fractions:

```text
thr = alpha (fast pole d_t) + beta (slow pole d_h) + gamma(k)
alpha = inc + gain (1 - d_h) d_t / (d_t - d_h)    = 0.47229 at the defaults
beta  = -gain (1 - d_h) d_h / (d_t - d_h)         = 0.02783
gamma(k) = -gain target (1 - d_t^(k+1)) / (1 - d_t)
```

The clamp breaks the linearity. The engine sits at a bound on up to 1.9 % of the steps of a held-out stimulus at the default time constants, and on up to 22.4 % at threshold tau 1000 ms.

## Circuits

Each state is a leaky integrator of a host-computed deposit, so a `FilterBilinear` section holds it exactly as it holds a synaptic branch (see [kernel-synaptic-filter.md](kernel-synaptic-filter.md)). The same rules carry over from that harness:

- per-step clocks;
- block-summed writes for a decimated section;
- the pole limit;
- the converters.

| Class | On the chip | On the host | Readouts |
|---|---|---|---|
| cascade | a rate section on the spikes; a threshold section on `inc s + gain (rate - target)` | the deposit, from the rate read one step earlier | two |
| cascade/clamp | as cascade | also deposits the clamp's correction, `post - pre - inc s`, one step late from its read | two |
| parallel/host-sum | a fast section (`alpha`) and a slow section (`beta`), both on the spikes | `gamma(k)`, and the sum | two |
| parallel/clamp | as parallel/host-sum | the clamp as a digital leaky state, `corr <- d_t corr + (post - pre - inc s)` | two |
| parallel/analogue-sum | as parallel, summed on the chip by a SumInv stage (ASSUMED, not decoded) | `gamma(k)` | one |
| split | the threshold section only | the rate EMA (one multiply-add per step), the homeostatic term and the clamp correction | one |

Two notes on the host's part:

- **Clamp correction.** For an ideal device, every clamp correction above is exact. The host knows `pre` (its read) and whether the neuron fired, so it knows what the engine's clamp did.
- **Decimated sections.** The host predicts the offset between ticks from its last read and the deposits it has written since (`d^since x_read + pending`). The `/no-predict` ablation holds the last read instead.

Class names add the converters as `<DAC>-<ADC>-bit` (one number when both are the same), `/synced` when the host writes are phase-locked to the CAB clocks (ASSUMED), and `/no-predict`.

## Method

The method follows the synaptic filter's and the active dendrite's.

- **Suites.** The training and held-out suites use disjoint seed namespaces, and the tests check that both are deterministic. Segments are capped at 40 s.
  - **Training:** isolated spikes (8); constant Poisson rates at 0, 1, 2 and 5 times the target (0-15 Hz); a step to 5 times the target and back to zero; 60-150 Hz bursts; a 0.5 Hz rate modulation; a closed-loop drive at 6, 10 and 16 (OU noise, σ 2).
  - **Held-out:** isolated spikes (10); rates at 0.5, 1.5, 3 and 8 times the target (1.5-24 Hz); a step to 3 times the target; 80-200 Hz bursts of 100-400 ms; 0.2 Hz and 2 Hz modulations; a closed-loop drive at 5, 8, 12 and 20 (σ 2.5).
- **Device.** Each design is simulated clock by clock, with:
  - capacitor-ratio mismatch (0.1 %, 1 sigma);
  - auto-nulled op-amp offsets;
  - noise;
  - the measured integrator leak;
  - host write latency (measured) and jitter (20 µs, ASSUMED);
  - converter quantisation;
  - clipping at the rails.

  The host reads each section at the end of the step and hands the neuron `clamp(d_thr x)` at the next, in the engine's own order, so no latency is added.
- **Closed loop.** On the drive stimuli the neuron is in the loop: the design's offset sets when it fires, and its spikes feed the design. The engine's neuron runs the same drive against the engine's offset.
- **Tuning.** Coordinate descent on the training suite only, over:
  - each section's clock (the synaptic filter's lattice: one tick every 15, 12, 8, 6, 4, 3 or 2 steps, or 1 to 64 ticks per step);
  - the headroom (1.2 to 6 times the training range).

  The score is the worst metric-to-threshold ratio over 8 device instances drawn from the training seed namespace.
  - A design with a hardware-rule violation scores worse than any realisable one.
  - A design that fails the functional verdict is ranked after every one that passes, as in the synaptic filter's tuner.
- **Verdicts.** Held-out, over 8 other device instances. A design with a violation passes nothing. All thresholds are PROPOSED.
  - **Functional:** RMS error of the offset the neuron uses, over the engine's range on each open-loop stimulus, at most 5 %.
  - **Biological:**

    | Check | Measure | Threshold |
    |---|---|---|
    | Kernel peak | the mean offset response to an isolated spike, peak, relative | 5 % |
    | Kernel tau | the same response's decay, fitted against the engine's own fit | 5 % |
    | Set-point | the late offset at each constant rate, over the engine's span across rates | 5 % |
    | Homeostatic tau | the offset's relaxation after the rate step, fitted | 5 % |
    | Clamp occupancy | fraction of steps whose transition clamps, absolute | 0.05 |
    | Closed-loop rate | RMS of 500 ms window rates, relative to the engine's mean | 5 % |
    | Adaptation | late-to-early rate ratio on each drive segment, relative | 5 % |
    | Late rate | the rate over the last 30 % of each segment (the homeostatic rate), relative | 5 % |

  - **Kernel baseline.** The kernel is measured against the same system's trace on the stimulus with its spikes removed. Without that baseline, the homeostatic drift between spikes enters the kernel: the rate sits below target, so the offset relaxes towards `-gain target tau_thr`. At threshold tau 1000 ms the drift carries the tail through zero, and the log-linear fit then gave the engine 3006 ms on the training spikes and 873 ms on the held-out ones (finding 8).
  - **Closed-loop floor.** The summary also reports how far the closed-loop metrics move when the engine is run against itself with a constant `eps` added to the offset its neuron uses. That floor separates a design's error from the neuron's own sensitivity to spike timing.

## Findings

All findings are SIMULATED unless marked otherwise.

### 1. The clamp must be corrected on the host

Every class without a clamp correction fails the functional verdict on every instance:

- offset NRMSE 12-15 %;
- clamp occupancy off by about 0.2.

The engine stores `clamp(thr + inc)` after a spike, so bursts pin it at the upper bound. An unclamped section integrates past the bound and then takes the extra charge back out over the threshold tau.

The host already knows what the clamp did, because it knows `pre` (its read) and whether the neuron fired. Depositing the difference, one step late, is exact for an ideal device. With the correction, the clamp occupancy error falls to 0.002.

### 2. Host writes must be phase-locked to the CAB clocks (ASSUMED)

Every class with free-running host writes carries a hardware-rule violation, for two reasons:

- **The 200 ms threshold pole.** It cannot tick faster than about 1.28 times per step: the codes reach `tau x ticks per step <= 256`. At one tick per step, the 1 ms clock period is not shorter than the 0.88 ms a host input is surely held, so an input can fall between ticks.
- **The 2 s rate pole.** It needs a tick every 8 or more steps (125 Hz, Cint 253 with the leak). That works only with deposits block-summed between ticks, which needs writes locked to the tick.

This is the same phase-locked host tick that the synaptic filter's slow NMDA branch and the active dendrite's slow calcium need.

### 3. With 16-bit converters, every architecture passes at the default time constants

| Design | Clocks (Hz) | Functional | Biological | Worst ratio | Per chip |
|---|---|---|---|---|---|
| cascade/clamp/16-bit/synced | 1000 / 125 | 8/8 | 8/8 | 0.55 | 1 |
| parallel/clamp/16-bit/synced | 500 / 125 | 8/8 | 8/8 | 0.57 | 1 |
| split/clamp/16-bit/synced | 1000 | 8/8 | 8/8 | 0.57 | 3 |
| parallel/analogue-sum/clamp/16-bit/synced | 250 / 125 | 8/8 | 8/8 | 0.91 | 2 |

What limits the number per chip:

- **Two-section designs: the analogue I/O cells.** They use four of the seven cells (an input and an output per section).
- **analogue-sum: the op-amps.** It uses three cells and three op-amps, so two fit in the chip's eight.
- **split: three per chip.** It uses one section, so two cells.

### 4. A 12-bit input DAC loses the homeostasis when one section takes both terms

In cascade and split, the threshold section's input carries both terms:

- the spike increment, 0.5;
- the homeostatic term, which is 7.5e-4 per step at rest (`gain x target`).

With 12-bit converters these classes still pass the functional verdict, but the homeostatic tau is off by 270-300 % at the default time constants. In `split/clamp/12-bit/synced`, the threshold DAC's full scale is 9.1, because 15 block-summed steps arrive per 66.7 Hz tick. Its LSB is therefore 4.4e-3, and the homeostatic deposit of a tick is about 2.5 LSB.

Swapping one converter at a time shows it is the DAC:

| Split variant | Biological | Homeo tau |
|---|---|---|
| 16-bit DAC, 12-bit ADC | 7/8 | 1.91 % (the failing instance: closed-loop adaptation 7.34 %) |
| 12-bit DAC, 16-bit ADC | 0/8 | 273.50 % |

The 16-bit DAC at 1 kHz resolves the homeostatic term as about 16 LSB a step.

The parallel classes do not have the problem:

- Their sections take only spike counts.
- The homeostatic target term `gamma(k)` is digital on the host.

So `parallel/clamp/12-bit/synced` passes 8/8 (worst ratio 0.65), and so does `parallel/clamp/8-16-bit/synced`, with 8-bit input DACs (0.61).

### 5. Decimated sections need the host's between-tick prediction

Between ticks, the host estimates a section as `d^since x_read` plus the deposits written since. Holding the last read instead (`/no-predict`):

- passes 7/8 at the default time constants (closed-loop adaptation 7.32 % on one instance);
- passes 0/8 at threshold tau 1000 ms (homeostatic tau 5.4 %, clamp occupancy 0.11).

### 6. The closed-loop errors sit on a spike-timing floor

Nearly every passing design shows the same closed-loop errors: adaptation and late rate of 2.76 %, and window rate of 2.5-3 %. The engine run against itself with a constant `eps` added to its neuron's offset gives:

| eps | Window rate | Adaptation | Late rate |
|---|---|---|---|
| 1e-6 | 0.68 % | 0.08 % | 0.08 % |
| 1e-4 | 0.12 % | 0.00 % | 0.00 % |
| 1e-2 | 2.27 % | 2.76 % | 2.76 % |

- **The designs land on the eps = 1e-2 row.** That is the size of their offset error, about a 1 % NRMSE of the offset.
- **The floor is a granularity effect.** Moving one spike changes a segment's late rate by about that much.
- **It is not monotonic in eps.** At this level the closed loop is chaotic.
- **Margin.** The PROPOSED 5 % thresholds sit about twice above the floor. The instances that fail at 7.3 % have lost one more spike than the floor.

### 7. At slow time constants only split comes close

With threshold tau 1000 ms and homeostasis tau 3500 ms, no class passes 8/8 biological. The engine sits at a clamp bound on up to 22.4 % of the steps of a held-out stimulus, and its closed-loop neuron fires at 16.3 Hz on average.

| Design | Clocks (Hz) | Functional | Biological | Worst ratio | Per chip | What fails |
|---|---|---|---|---|---|---|
| split/clamp/16-bit/synced | 125 | 8/8 | 7/8 | 1.20 | 3 | homeostatic tau 6.01 % on one instance |
| split/clamp/16-12-bit/synced | 166.7 | 8/8 | 6/8 | 1.32 | 3 | homeostatic tau 6.60 % |
| cascade/clamp/16-bit/synced | 166.7 / 66.7 | 8/8 | 5/8 | 1.71 | 1 | homeostatic tau 8.53 % |
| parallel/analogue-sum/clamp/16-bit/synced | 125 / 66.7 | 8/8 | 0/8 | 3.68 | 2 | clamp occupancy 0.18 |
| parallel/clamp/16-bit/synced | 66.7 / 66.7 | 1/8 | 0/8 | 3.60 | 1 | offset NRMSE 6.05 %, clamp occupancy 0.18 |

Why each kind fails:

- **Parallel.** The decomposition breaks when the clamp is active much of the time. The sections carry the unclamped response: at the default time constants the unclamped offset already reaches 8.9 on the training suite, against the clamp's 5. The host's correction then cancels a large state, so the sections' pole and gain errors show, and the fast section reaches the rail on bursts.
- **Cascade.** It runs its 3.5 s rate section at 66.7 Hz, close to the pole limit (Cint 240).
- **Split.** It computes the rate exactly on the host. What remains is the threshold section's error, which the homeostatic tau fit amplifies.

### 8. The increment kernel needs a no-spike baseline

The first runs measured the kernel as `used[e + i] - used[e]`. At threshold tau 1000 ms this gave errors of 200-290 % to designs that track the engine to 1 % NRMSE. The cause was the measurement:

- **The drift.** Between isolated spikes, the rate is below target, so the homeostatic term pulls the offset down continuously, towards `-gain x target x tau_thr` (-0.75 here). That drift carries the tail through zero.
- **The fit.** A log-linear fit between 0.8 and 0.1 of the peak then swings on 0.02 differences in the tail. The engine against itself gave 3006 ms on one seed and 873 ms on another.

The harness now subtracts each system's own trace on the same stimulus with the spikes removed. Below the clamp, both states are linear in the spikes, so the difference is the spike's response. After the fix, the engine's kernel fits 1374 ms and 1361 ms on the two suites (the blend of the 1000 ms and 3500 ms poles), and the passing designs agree within 3 %.

The same fix applies to the default run. It changed no verdict there.

## Results

At the default time constants:

| Design | Clocks (Hz) | Functional | Biological | Worst ratio | Per chip |
|---|---|---|---|---|---|
| cascade/12-bit | 1000 / 66.7 | 0/8 | 0/8 | n/a (2 violations) | 1 |
| cascade/12-bit/synced | 83.3 / 83.3 | 0/8 | 0/8 | 60.52 | 1 |
| cascade/16-bit/synced | 1000 / 83.3 | 0/8 | 0/8 | 4.46 | 1 |
| cascade/clamp/12-bit/synced | 83.3 / 125 | 8/8 | 0/8 | 55.41 | 1 |
| **cascade/clamp/16-bit/synced** | 1000 / 125 | **8/8** | **8/8** | **0.55** | 1 |
| cascade/clamp/16-bit/synced/no-predict | 1000 / 125 | 8/8 | 7/8 | 1.46 | 1 |
| parallel/host-sum/12-bit/synced | 1000 / 125 | 0/8 | 0/8 | 3.97 | 1 |
| parallel/host-sum/16-bit/synced | 1000 / 125 | 0/8 | 0/8 | 3.97 | 1 |
| **parallel/clamp/12-bit/synced** | 500 / 66.7 | **8/8** | **8/8** | **0.65** | 1 |
| **parallel/clamp/8-16-bit/synced** | 166.7 / 125 | **8/8** | **8/8** | **0.61** | 1 |
| **parallel/clamp/16-bit/synced** | 500 / 125 | **8/8** | **8/8** | **0.57** | 1 |
| parallel/analogue-sum/16-bit/synced | 500 / 125 | 0/8 | 0/8 | 4.49 | 2 |
| **parallel/analogue-sum/clamp/16-bit/synced** | 250 / 125 | **8/8** | **8/8** | **0.91** | 2 |
| **parallel/analogue-sum/clamp/8-16-bit/synced** | 500 / 125 | **8/8** | **8/8** | **0.75** | 2 |
| split/12-bit | 1000 | 0/8 | 0/8 | n/a (1 violation) | 3 |
| split/clamp/12-bit | 1000 | 0/8 | 0/8 | n/a (1 violation) | 3 |
| split/clamp/12-bit/synced | 66.7 | 8/8 | 0/8 | 55.44 | 3 |
| **split/clamp/16-bit/synced** | 1000 | **8/8** | **8/8** | **0.57** | 3 |
| split/clamp/16-12-bit/synced | 1000 | 8/8 | 7/8 | 1.47 | 3 |
| split/clamp/12-16-bit/synced | 83.3 | 8/8 | 0/8 | 54.70 | 3 |

The full tables, with every metric, the codes, violations and parts, are in [results/adaptive-threshold-2026-12-09/summary.md](results/adaptive-threshold-2026-12-09/summary.md). The slow case (1000 ms, 3500 ms) is in [summary-tau-1000-3500.md](results/adaptive-threshold-2026-12-09/summary-tau-1000-3500.md); its leading rows are in finding 7.

## Recommended circuit (SIMULATED)

**`split/clamp/16-bit/synced`.** One threshold section on the chip, a 16-bit input DAC and a 16-bit ADC (both ASSUMED external parts), with host writes phase-locked to the CAB clock (ASSUMED).

Each step, the host:

- runs the rate EMA and the homeostatic term (one multiply-add each);
- adds the spike increment and the clamp correction;
- writes the deposit;
- reads the section;
- hands the neuron `clamp(d_thr x)`.

Why this one:

- **Default time constants.** It passes 8/8 and 8/8 (worst ratio 0.57).
- **Slow time constants.** It is the closest class at 1000/3500 ms (8/8 functional, 7/8 biological).
- **Density.** It packs three per chip.
- **No ceiling.** It has no limit on the homeostasis tau (see Limits).

| Time constants | Section | f_clk | SYS/CAB divider | Steps per tick | Cin | Cint | Cout | tau realised | Headroom | R_in | R_f | C_f |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 200 ms, 2000 ms (default) | threshold | 1 kHz | 32/500 | 1 | 20 | 200 | 1 | 200.1 ms | 3 | 50 MΩ | 1 GΩ | 200 pF |
| 1000 ms, 3500 ms | threshold | 125 Hz | 256/500 | 8 | 203 | 251 | 2 | 1000.0 ms | 1.5 | 39.4 MΩ | 4 GΩ | 251 pF |

- **Full scale.** The DAC's full scale is the largest training deposit times the headroom (1.52 at the default time constants). The section's own range is the engine's largest stored offset on the training suite (5.0, the clamp's upper bound) times the same headroom.
- **Continuous-time equivalent.** An inverting lossy integrator with tau = R_f·C_f, using an ASSUMED 1 pF unit capacitor. On a PCB, scale the impedances.

The alternatives, by what they keep on the chip:

- **Rate homeostasis on the chip.** `cascade/clamp/16-bit/synced` (worst ratio 0.55; threshold section at 1 kHz with Cin 20, Cint 200, Cout 1; rate section at 125 Hz, divider 256/500, Cin 39, Cint 253, Cout 1, tau 1996 ms), one per chip. At 1000/3500 ms it passes 5/8.
- **Cheaper converters, all state on the chip.** `parallel/clamp/12-bit/synced` (0.65) or `parallel/clamp/8-16-bit/synced` (0.61; fast section at 166.7 Hz with Cin 36, Cint 99, Cout 3; slow at 125 Hz with Cin 39, Cint 253, Cout 1). These pass only at the default time constants. When the engine clamps often, they fail (finding 7).

## Limits

- **Homeostasis tau above about 3.8 s cannot be built in one section at real time.**
  - Phase-locked writes need a whole number of steps per tick.
  - With the 16 MHz ACLK and two dividers of at most 510, the slowest such clock is 66.7 Hz, one tick every 15 steps. Sixteen steps would need 62.5 Hz, which the dividers cannot make. The measured floor is 62.7 Hz.
  - The codes reach a per-tick leak of about 1/256, so tau ≤ about 256 × 15 ms = 3.84 s.
  - The GA samples the homeostasis tau up to 10 s (`src/ga.rs:5293`), so part of its range is out of reach. Its threshold-tau range (up to 1 s) needs only a tick every 4 steps and is reachable.

  Four routes would reach the rest of the range:

  1. **Rate on the host (split, recommended).** No limit. The cost is a multiply-add per step on the host.
  2. **A slower ACLK (ASSUMED, not measured).** A 4 MHz master clock would allow one tick every 60 steps and tau up to about 15 s. The leak and droop at such clocks are unmeasured: the bound used here was timed only down to 62.7 Hz.
  3. **A host-assisted pole (not tried).** The host deposits a correction proportional to its read, cancelling part of the section's decay. This puts the slow pole in host arithmetic and amplifies offsets and ADC noise by the ratio.
  4. **A slower engine step.** This changes the biological cadence, so it is not proposed without the user's agreement.
- **Converters, phase-locked writes and SumInv are ASSUMED.** The Pi.Ka has no ADC path, and the phase-locked host tick is not built.
- **The closed-loop metrics cannot resolve below about 3 %** (finding 6).

## Metrics are PROPOSED

The thresholds (5 %, and 0.05 for the clamp occupancy) are proposals, chosen to match the synaptic filter and the active dendrite. The kernel baseline (finding 8) and the closed-loop floor (finding 6) are part of the proposal.

## Open items

- **Hardware validation.** This needs a 16-bit DAC and ADC on the Pi.Ka, and the phase-locked host tick shared with the slow NMDA branch and slow calcium.
- **Homeostatic tau at slow time constants.** `split/clamp/16-bit/synced` misses on one instance at 1000/3500 ms (6.01 %). Two things are open:
  - whether a longer rate step in the suites (a better-conditioned fit) or a finer threshold section clock closes it;
  - whether that one instance is a real error or the fit.
- **Burst-heavy parallel designs.** A per-section clamp (a comparator-limited fast section) might keep parallel working when the engine clamps often. Not tried.
- **SumInv.** The analogue-sum layout is in no decoded design.
- **GA range coverage.** Only the default and one slow point were run. The corners (threshold tau 10 ms, homeostasis tau 100 ms or 10 s) were not.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel adaptive-threshold --out D [--tau-ms THR,HOMEO]
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8).
- **Time constants.** `--tau-ms 1000,3500` reproduces the slow case. Both values must be in (0, 10000] ms.
- **Run time.** About a minute for either set of time constants.
- **Output.** It writes `D/report.json` and `D/summary.md`.
