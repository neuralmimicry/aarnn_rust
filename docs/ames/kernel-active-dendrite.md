# Active-dendrite kernel on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_active_dendrite.rs`, which reuses the synaptic-filter simulator. Two inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`), and one `FilterBilinear` low-pass section on its own (tau 5 ms to 1.02 s on CAB clocks of 51.3 kHz down to 250 Hz, mean error 0.32 %, 7 Dec 2026). The comparator, the LUT input path and the IO5 lines used below are decoded or measured as parts, but not in this circuit. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

Can the AN231E04 compute the engine's active dendritic compartment, `aarnn::dynamics::apply_active_dendritic_compartment`, closely enough to pass the biological verdict on held-out inputs? Where should the plateau trigger go, and can it be built from parts that are already decoded on the Pi.Ka?

## The kernel

The Runner applies the compartment once per hidden neuron per step, to the current that reaches the dendrite after the synaptic filter, neuromodulation, gap junctions and volume transmission:

```text
drive   = 0.75 max(I, 0) + 0.25 max(stim, 0) bf
ca      <- ca d_ca + influx drive
over    = max(ca - threshold, 0)
trigger = over / (1 + over)
plateau <- plateau d_p + trigger (1 - d_p)
gain    = clamp(1 + plateau_gain plateau bf, 1, 3)
I       <- I gain             (I >= 0)
I       <- I (1 + (gain - 1) / 4)   (I < 0)
```

- The engine defaults are: calcium tau 120 ms, plateau tau 350 ms, influx 0.10, threshold 1.0, plateau gain 0.40.
- The GA samples calcium tau from 40 to 400 ms and plateau tau from 100 to 1200 ms (`src/ga.rs`).
- `stim` and `bf` come from the morphology (`hidden_dendritic_structure_signal`). Without morphology they are 0 and 1, which is what the runs below use.
- The decays are `d = exp(-dt / tau)` at dt = 1 ms.

The reference is the engine function itself, called step by step. It is not a copy.

Below threshold, the steady calcium stays under the threshold and the plateau is exactly zero. The plateau's onset current is `I_th = threshold (1 - d_ca) / (0.75 influx)`, about 0.11 at the defaults. The stimuli are scaled in multiples of it.

## Circuits

Calcium is a leaky integrator of a host-computed deposit, so a `FilterBilinear` section holds it exactly as it holds a synaptic branch (see [kernel-synaptic-filter.md](kernel-synaptic-filter.md)): per-step clocks, block-summed writes for a decimated section, the same pole limit and the same converters. The question is where the trigger goes.

| Class | Trigger | Plateau | Host reads | Parts |
|---|---|---|---|---|
| host-trigger | host, from calcium | host | calcium through an ADC | section measured; converters ASSUMED |
| lut-trigger | the chip's LUT as a TransferFunction on calcium | a second `FilterBilinear` section fed from the LUT | plateau through an ADC | TransferFunction and the LUT-to-section routing not decoded (ASSUMED) |
| comparator | the CAB's comparator at the threshold: a binary trigger | host | the IO5 line, k times per step | LUT input path, section, comparator and IO5 lines all decoded or measured |
| comparator-dither | a comparator against a periodic reference `threshold + r(phi)`, `r = phi / (1 - phi)` | host | the IO5 line, k times per step | PeriodicWave decoded; offsetting it and routing it to the comparator not decoded (ASSUMED) |

In the dither class, the fraction of the waveform's phases for which calcium exceeds the reference is `P(phi < over / (1 + over)) = over / (1 + over)`, which is the engine's trigger. The waveform is the chip's 256-sample LUT, so its levels are 8-bit and it cannot reach past the rail: the duty saturates at the largest phase whose level is below the rail. The host's reads fall at phases incommensurate with the waveform's period, and its timing jitter (20 µs, ASSUMED) randomises them further, so each read is close to a Bernoulli trial.

## Method

The method follows the synaptic filter's:

- **Suites.** The training and held-out suites use disjoint seed namespaces.
  - Training: OU currents, bursts, five current steps, a ramp through the onset and a calcium pulse.
  - Held-out adds local stimulus, two modulated currents, larger bursts, seven current steps from 0.5 to 12 onset currents (two of them below threshold), a different ramp and a different pulse.
- **Device.** Each design is simulated clock by clock, with:
  - capacitor-ratio mismatch;
  - auto-nulled op-amp offsets and a comparator offset (0.78 mV, 1 sigma);
  - noise;
  - host write latency (measured) and jitter (ASSUMED);
  - converter quantisation;
  - clipping at the rails.
- **Tuning.** Coordinate descent on the training suite only, over:
  - the calcium clock (one tick every four steps up to 16 ticks per step);
  - the plateau clock (lut-trigger);
  - the waveform clock (dither: periods of 1.024 ms, 256 µs or 64 µs);
  - the calcium range (1 to 6 times the training maximum).

  The score is the worst metric-to-threshold ratio over 8 device instances drawn from the training seed namespace. A design with a hardware-rule violation scores worse than any realisable one and passes nothing.
- **Verdicts.** Held-out, over 8 other device instances:
  - **Functional:** RMS error of the dendritic boost (output current minus input current) over the engine boost's range on each stimulus, at most 5 %. The range is floored at a tenth of the largest boost the current could get. The whole output current is not used, because the host already holds the input current exactly, so any design would pass on it.
  - **Biological:**

    | Check | Measure | Threshold |
    |---|---|---|
    | Plateau curve | steady plateau at each held current step, absolute | 0.05 |
    | Onset | current at which the plateau first passes 0.05 on the ramp, relative | 5 % |
    | Leak | plateau above the engine's on the sub-threshold steps | 0.05 |
    | Calcium tau | fitted on the pulse decay, against the engine's own fit (host-trigger only) | 5 % |
    | Plateau tau | the same, on the plateau | 5 % |
    | Gain | largest error of the current gain | 0.05 |

## Findings

### 1. A binary comparator cannot stand in for the trigger

The comparator class is the only one built entirely from parts that are decoded or measured on the Pi.Ka: the 8-bit LUT input path, the `FilterBilinear` section, the comparator in the GainBilinearComparator layout, and an IO5 line to the Pi. It fails both verdicts on every device instance, with or without phase-locked writes and at 1, 4 or 16 reads per step:

- **Plateau curve error 0.83.** Just above threshold the engine's trigger is small (0.17 at 1.2 onset currents), but a comparator outputs 1, so the plateau heads for 1.
- **Onset 9 % early.** The binary plateau passes 0.05 within about 18 ms of calcium crossing the threshold, earlier on the ramp than the engine's graded one.
- **Boost error 68 %.**
- **Below threshold it is clean** (leak 0): the comparator never fires there.

More reads per step do not help. Calcium changes slowly, so all the reads in a step see the same side of the threshold. The regression test is `a_binary_comparator_trigger_bends_the_plateau_curve`.

### 2. A dithered reference restores the graded trigger without an ADC

Sweeping the comparator's reference through `threshold + phi / (1 - phi)` makes the fraction of high reads equal to `over / (1 + over)`, so the host's plateau sees the engine's trigger on average.

| Reads per step | Biological | Plateau curve | Onset | Plateau noise (RMS, settled steps) | Noise above the clipping floor |
|---|---|---|---|---|---|
| 1 | 7/8 | 0.052 | 2.4 % | 0.021 | 0.016 |
| 4 | **8/8** | 0.043 | 1.4 % | 0.016 | 0.008 |
| 16 | **8/8** | 0.039 | 0.9 % | 0.015 | 0.005 |

- **The noise falls about as 1/sqrt(k).** Each read is close to a Bernoulli trial with p = trigger. The plateau's exponential average over 350 steps acts like a mean of about 700 steps of reads, so its noise is about `sqrt(p (1 - p) / (700 k))`, at most 0.019/sqrt(k). The last column takes the 0.014 that every class shares (finding 6) out in quadrature. The regression test is `more_comparator_reads_per_step_cut_the_dither_noise`.
- **No ADC.** The Pi reads one IO5 line, which it already does for the rhythm slots. Reading it 16 times per step is 16 kS/s.
- **What is ASSUMED.** The waveform is the chip's PeriodicWave (decoded), but offsetting it to start at the threshold and routing it to the comparator's second input are not decoded. The input needs an external DAC, because the dither occupies the chip's one LUT.
- **Packing.** Two instances per chip, limited by the two IO5 lines that reach the Pi. One waveform can serve both.

The regression test for the restored trigger is `a_dithered_reference_restores_the_graded_trigger`.

### 3. With an ADC, the trigger belongs on the host

`host-trigger/12-bit` passes both verdicts on all 8 instances with free-running host writes, 12-bit converters and calcium at 2 kHz (two ticks per step). Phase-locked writes and 16 bits change nothing that matters at the default time constants.

The plateau and the gain are then digital, so the plateau time constant is exact (0.00 % error) and has no clock limit. Calcium is the only analogue state, and its time constant is within 0.5 %.

Three instances fit per chip, limited by the analogue I/O cells: one input and one output each.

### 4. An on-chip plateau section works at 350 ms but not across the GA range

`lut-trigger` integrates the plateau in a second section fed from the LUT. At the default plateau tau of 350 ms it passes 8/8, with both sections at 500 Hz (one tick every two steps) and a plateau tau within 0.5 %.

At 1200 ms, the top of the GA range, no single section holds the plateau. One tick every four steps, at the 250 Hz floor, still leaves `1 - d^4 = 1/301`, below the codes' 1/256. The design therefore carries a violation and passes nothing. The regression test is `a_slow_plateau_fits_on_the_host_but_not_in_one_section`.

It also takes the chip's one LUT (one instance per chip), and its layout is ASSUMED. Keeping the plateau on the host is simpler and covers the whole range.

### 5. Slow calcium needs a decimated clock and phase-locked writes

At calcium tau 400 ms, one tick per step already needs `1 - d = 1/400`, below the codes' 1/256, and more ticks per step need less. One tick every K steps realises it, but only with block-summed writes locked to the tick, as for the synaptic filter's slow NMDA branch. Every class with free-running writes therefore carries a violation.

With calcium tau 400 ms and plateau tau 1200 ms:

| Design | Calcium clock | Biological | Plateau curve | Onset |
|---|---|---|---|---|
| host-trigger/16-bit/synced | 250 Hz (K = 4) | **8/8** | 0.005 | 0.6 % |
| host-trigger/12-bit/synced | 250 Hz (K = 4) | **8/8** | 0.035 | 0.7 % |
| dither/k16/synced | 250 Hz (K = 4) | **8/8** | 0.035 | 1.4 % |
| lut-trigger (both) | 250 Hz | 0/8 (plateau violation) | 0.545 | 3.9 % |
| every free-running class | | 0/8 (calcium violation) | | |

### 6. The remaining error is calcium clipping beyond the training range

Every graded class shows a plateau curve error of about 0.036 at the default time constants, the same on all 8 instances and at 12 or 16 bits. It comes from the held-out 12-onset-current step, which drives calcium to 12, twice the training maximum.

The tuner chose a calcium range of about 8.4 from the training suite, so calcium clips there. The trigger then reads 0.881 instead of 0.917. In the slow run the 16-bit host design chose three times the training range and its curve error fell to 0.005.

## Results

Held-out verdicts over 8 device instances at the default time constants (calcium 120 ms, plateau 350 ms), with the measured Pi.Ka host path. The full tables, the codes and the assumptions are in:

- [results/active-dendrite-2026-12-09/summary.md](results/active-dendrite-2026-12-09/summary.md) (default);
- [summary-tau-400-1200.md](results/active-dendrite-2026-12-09/summary-tau-400-1200.md) (calcium 400 ms, plateau 1200 ms).

| Design | Clocks (Hz) | Functional | Biological | Boost NRMSE max | Curve | Onset | Leak | Calcium tau | Plateau tau | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|
| host-trigger/12-bit | 2000 | 8/8 | **8/8** | 1.24 % | 0.036 | 0.52 % | 0.000 | 0.48 % | 0.00 % | 3 (I/O cells) |
| host-trigger/12-bit/synced | 1000 | 8/8 | **8/8** | 1.24 % | 0.036 | 0.35 % | 0.000 | 0.25 % | 0.00 % | 3 (I/O cells) |
| host-trigger/16-bit/synced | 1000 | 8/8 | **8/8** | 1.24 % | 0.036 | 0.21 % | 0.000 | 0.16 % | 0.00 % | 3 (I/O cells) |
| lut-trigger/12-bit/synced | 500 / 500 | 8/8 | **8/8** | 1.15 % | 0.033 | 0.52 % | 0.001 | n/a | 0.50 % | 1 (LUT) |
| lut-trigger/16-bit/synced | 500 / 500 | 8/8 | **8/8** | 1.14 % | 0.033 | 0.60 % | 0.000 | n/a | 0.34 % | 1 (LUT) |
| dither/k16 | 2000, wave 250 k | 8/8 | **8/8** | 1.31 % | 0.039 | 0.90 % | 0.000 | n/a | 0.00 % | 2 (IO5 lines) |
| dither/k16/synced | 1000, wave 250 k | 8/8 | **8/8** | 1.35 % | 0.039 | 0.88 % | 0.000 | n/a | 0.00 % | 2 (IO5 lines) |
| dither/k4 | 2000, wave 250 k | 8/8 | **8/8** | 1.40 % | 0.043 | 1.36 % | 0.000 | n/a | 0.00 % | 2 (IO5 lines) |
| dither/k1 | 2000, wave 1 M | 8/8 | 7/8 | 1.82 % | 0.052 | 2.40 % | 0.000 | n/a | 0.00 % | 2 (IO5 lines) |
| comparator/k1, k4, k16 | 2000 | 0/8 | 0/8 | 68.5 % | 0.829 | 9.1 % | 0.000 | n/a | 0.00 % | 1 (LUT) |
| comparator/k16/synced | 1000 | 0/8 | 0/8 | 68.2 % | 0.829 | 9.0 % | 0.000 | n/a | 0.00 % | 1 (LUT) |

The largest gain error of a class that passes 8/8 is 0.027 (dither/k4). The calcium time constant is reported only where the host reads calcium (host-trigger). A plateau tau of 0.00 % means the plateau is computed on the host and is exact.

## Recommended circuits (SIMULATED)

**With an ADC: `host-trigger/12-bit`.** One calcium section, a 12-bit input DAC and a 12-bit ADC, with free-running host writes.

| Section | f_clk | SYS/CAB divider | Cin | Cint | Cout | tau realised | R_in | R_f | C_f |
|---|---|---|---|---|---|---|---|---|---|
| Calcium | 2 kHz | 16/500 | 1 | 240 | 1 | 120.25 ms | 500 MΩ | 500 MΩ | 240 pF |

- The calcium range is the training maximum (headroom 1.0, an effective full scale of 8.4 calcium units after the Cin = 1 rounding).
- The host computes the trigger, plateau and gain with the engine's own arithmetic.
- The continuous-time equivalent is an inverting lossy integrator with tau = R_f·C_f, using an ASSUMED 1 pF unit capacitor. On a PCB, scale the impedances: for example R_f = 1.2 MΩ with C_f = 100 nF.

**Without an ADC: `dither/k16`.** The same calcium section, the comparator, and a 256-sample reference waveform at 250 kHz (period 1.024 ms) from 0.119 of full scale to the rail. The host reads one IO5 line 16 times per step and needs a 12-bit input DAC. The comparator-against-waveform layout is ASSUMED.

**Slow time constants (calcium 400 ms, plateau 1200 ms).** Use `host-trigger/16-bit/synced` or `dither/k16/synced`. Calcium runs at 250 Hz, one tick every four steps, with codes Cin 3, Cint 199, Cout 2 and block-summed writes locked to the tick. The host design used three times the training range.

**Packing.**

| Design | Instances per chip | Limited by |
|---|---|---|
| host-trigger | 3 | the seven analogue I/O cells (one input and one output each) |
| dither | 2 | the two IO5 lines |
| comparator and lut-trigger | 1 | the one LUT |

Op-amps are never the limit: each design uses one, or two for lut-trigger.

## Open items

- **Hardware validation.** The comparator path could be built today, but it fails. The two passing routes each need parts the Pi.Ka lacks:
  - host-trigger: an input DAC and an ADC;
  - dither: an input DAC, plus decoding how to feed the comparator's second input from an offset PeriodicWave.
- **Slow calcium** needs the same phase-locked host tick as the synaptic filter's slow NMDA branch.
- **Not tried: a comparator ladder.** Several comparators at different thresholds would give a stepped trigger with decoded parts. With four steps the curve error would be about 0.1, so it is not expected to pass.
- **Morphology inputs.** Runs use a branching gain of 1. Local stimulus appears only in one held-out stimulus. Both enter only the host-computed deposit and the host-side gain.
- **Training range.** The calcium range comes from the training suite. A network whose dendrites see larger drives should widen it, as finding 6 shows.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel active-dendrite --out D [--tau-ms 400,1200] [--branching-gain 1.0]
```

The run is deterministic from `--seed` (default 1). It takes about 25 s on 6 threads at the default time constants and about 40 s at 400/1200 ms. It writes `D/report.json` and `D/summary.md`.
