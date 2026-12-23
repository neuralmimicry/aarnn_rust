# Soma membrane on the AN231E04, preset RS (SIMULATED)

Reference: the Runner's Izhikevich soma at dt = 1 ms (a 0.02, b 0.2, c -65 mV, d 8, peak 30 mV, refractory 2 ms, two Euler sub-steps, u from the new v) with the adaptive-threshold offset (tau 200 ms, increment 0.5, clamp [-2, 5], homeostasis gain 0.25). Rheobase of the bare model 4.000; stimuli are in rheobase units. Biological reference: the same model converged (0.005 ms). Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Tuned for | Clock (Hz) | Functional | Biological | Worst ratio func / bio | F-I func / bio | First ISI func / bio | Rheobase err bio | Coincidence func / bio | Latency func / bio | Adaptation err bio | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host/engine | both | host | 8/8 | 0/8 | 0.00 / 1.80 | 0.00 / 0.51 | 0.00 / 1.80 | 0.007 | 1.00 / 0.69 | 0.00 / 0.17 | 0.102 | host, 2 sub-steps per step |
| host/fine | both | host | 0/8 | 8/8 | 2.07 / 0.10 | 0.00 / 0.00 | 1.82 / 0.10 | 0.001 | 0.75 / 1.00 | 0.43 / 0.03 | 0.006 | host, 20 sub-steps per step |
| lut-full/chip-reset | both | 8000 | 0/8 | 0/8 | 12.00 / 6.00 | 12.00 / 6.00 | 2.27 / 2.18 | 0.207 | 0.75 / 0.48 | 0.43 / 0.41 | 0.167 | 1 (the chip's one LUT) |
| lut-full/host-reset | both | 8000 | 0/8 | 0/8 | 12.00 / 6.00 | 12.00 / 6.00 | 2.27 / 1.29 | 0.207 | 0.75 / 0.48 | 0.43 / 0.41 | 0.045 | 1 (the chip's one LUT) |
| lut-split/chip-reset/engine-tuned | engine | 32000 | 8/8 | 0/8 | 0.90 / 3.13 | 0.00 / 0.83 | 0.38 / 1.73 | 0.021 | 0.94 / 0.06 | 0.90 / 0.67 | 0.094 | 1 (the chip's one LUT) |
| lut-split/chip-reset/bio-tuned | biology | 2000 | 0/8 | 0/8 | 2.27 / 3.13 | 1.08 / 1.03 | 0.91 / 2.70 | 0.015 | 0.55 / 0.06 | 0.90 / 0.84 | 0.139 | 1 (the chip's one LUT) |
| lut-split-pwl/chip-reset/engine-tuned | engine | 2000 | 6/8 | 1/8 | 1.07 / 1.34 | 0.00 / 0.51 | 0.91 / 1.34 | 0.039 | 0.81 / 0.66 | 0.00 / 0.31 | 0.078 | 1 (op-amps) |
| lut-split-pwl/chip-reset/bio-tuned | biology | 8000 | 0/8 | 0/8 | 2.07 / 2.09 | 1.08 / 0.00 | 1.82 / 2.09 | 0.043 | 0.68 / 0.82 | 0.43 / 0.14 | 0.160 | 1 (op-amps) |
| lut-split-pwl/host-reset/engine-tuned | engine | 2000 | 8/8 | 0/8 | 0.91 / 1.34 | 0.00 / 0.51 | 0.69 / 1.34 | 0.039 | 0.84 / 0.66 | 0.00 / 0.31 | 0.081 | 1 (op-amps) |
| lut-split-pwl/host-reset/bio-tuned | biology | 8000 | 0/8 | 0/8 | 2.07 / 2.27 | 1.08 / 0.00 | 1.82 / 2.27 | 0.043 | 0.68 / 0.82 | 0.43 / 0.14 | 0.172 | 1 (op-amps) |
| lut-split-pwl/chip-reset/12-bit/engine-tuned | engine | 2000 | 6/8 | 2/8 | 1.57 / 1.34 | 0.00 / 0.51 | 1.36 / 1.34 | 0.039 | 0.81 / 0.66 | 0.00 / 0.31 | 0.078 | 1 (op-amps) |
| lut-split-pwl/chip-reset/12-bit/bio-tuned | biology | 8000 | 0/8 | 0/8 | 2.07 / 2.09 | 1.08 / 0.00 | 1.82 / 2.09 | 0.043 | 0.68 / 0.82 | 0.43 / 0.14 | 0.160 | 1 (op-amps) |
| lut-split-pwl/chip-reset/timed-refractory/engine-tuned | engine | 2000 | 6/8 | 1/8 | 1.07 / 1.34 | 0.00 / 0.51 | 0.91 / 1.34 | 0.039 | 0.81 / 0.66 | 0.00 / 0.31 | 0.078 | 1 (op-amps) |
| lut-split-pwl/chip-reset/timed-refractory/bio-tuned | biology | 32000 | 0/8 | 8/8 | 2.13 / 0.87 | 1.08 / 0.00 | 1.82 / 0.46 | 0.043 | 0.65 / 0.85 | 0.47 / 0.08 | 0.008 | 1 (op-amps) |
| pwq/chip-reset/engine-tuned | engine | 2000 | 0/8 | 0/8 | 6.00 / 4.26 | 6.00 / 3.00 | 5.77 / 4.26 | 0.143 | 0.06 / 0.03 | 2.06 / 1.63 | 0.097 | 1 (op-amps) |
| pwq/chip-reset/bio-tuned | biology | 8000 | 0/8 | 0/8 | 6.00 / 4.28 | 6.00 / 3.00 | 5.77 / 4.28 | 0.142 | 0.16 / 0.03 | 2.06 / 1.53 | 0.091 | 1 (op-amps) |
| pwl1/chip-reset | both | 2000 | 0/8 | 0/8 | 4.00 / 3.33 | 4.00 / 2.00 | 2.62 / 2.06 | 0.076 | 0.39 / 0.47 | 1.65 / 0.75 | 0.028 | 2 (op-amps) |

Thresholds (functional / biological): mean rate over each step within one spike, 5 / 10 % (floor 5 Hz) or a shift of the target F-I curve of at most 0.05 / 0.10 rheobase; first ISI within 1 ms + 10 % / 1 ms + 15 %; latency within 2 ms + 5 % / 3 ms + 10 % (F-I, first-ISI and latency columns show the error over its allowance), adaptation index 0.05 / 0.10 and burst fraction 0.10 / 0.15 (steps with at least four ISIs on both sides), ramp rheobase 0.05 / 0.05 rheobases, coincidence on noise (+-2 ms) at least 0.80 / 0.70, pulse responses differing 10 / 10 %, rebound spikes 0 / 1, u at a rail 1.0 / 1.0 per mille of ticks. The worst ratio is the largest metric over its threshold (below 1 passes).

## Recommendation

lut-split-pwl/chip-reset/timed-refractory/bio-tuned passes the biological verdict on 8/8 held-out instances and the functional verdict on 0/8, at 32000 Hz with 7 op-amps, 3 comparators, 1 SAR(s) and 1 LUT(s): 1 per chip (limited by op-amps). A LUT-based soma takes the chip's one LUT, so no second one fits on the chip whatever else is free.

## Engine against biology (references only, no device)

Conductance-based reference: Pospischil RS. Pospischil et al. (2008) Biol Cybern 99:427, regular-spiking cell (values as cited; verify against the paper's table).

| Measure | engine Izhikevich (dt 1 ms) | converged Izhikevich (0.005 ms) | Pospischil RS |
|---|---|---|---|
| rheobase (own units) | 2.652 model units | 2.653 model units | 1.768 uA/cm2 |
| steady rate at 1.1x rheobase (Hz) | 0.0 | 0.0 | 0.0 |
| steady rate at 1.5x rheobase (Hz) | 4.0 | 4.0 | 18.0 |
| steady rate at 2x rheobase (Hz) | 10.0 | 8.0 | 40.0 |
| steady rate at 3x rheobase (Hz) | 14.0 | 14.0 | 90.0 |
| steady rate at 4x rheobase (Hz) | 18.0 | 20.0 | 130.0 |
| initial rate at 2x (Hz) | 11.5 | 12.2 | 81.8 |
| adaptation index at 2x | 0.11 | 0.13 | 0.33 |
| burst ISI fraction at 2x | 0.00 | 0.00 | 0.00 |
| first-spike latency at 1.5x (ms) | 9.5 | 9.0 | 17.0 |
| first-spike latency at 3x (ms) | 4.5 | 4.2 | 6.5 |
| spike half-width (ms) | n/a | 0.173 | 0.717 |
| PRC at 1.5x: min / max advance | -0.068 / 0.288 | -0.049 / 0.258 | 0.002 / 0.249 |
| PRC type | type II (early pulses delay the next spike) | type II (early pulses delay the next spike) | type I (advances only) |
| subthreshold resonance (Hz), Q | 20.0, 1.31 | 20.0, 1.31 | 2.0, 1.02 |
| rebound spikes after -1x / -3x for 500 ms | 0 / 0 | 0 / 0 | 0 / 0 |
| rate on noise (1.2 +- 0.6 rheobase, Hz) | 7.0 | 7.0 | 17.4 |

- Spike coincidence on the same noise, engine Izhikevich (dt 1 ms) vs converged Izhikevich (0.005 ms): 0.71.
- Spike coincidence on the same noise, engine Izhikevich (dt 1 ms) vs Pospischil RS: 0.26.
- Spike coincidence on the same noise, converged Izhikevich (0.005 ms) vs Pospischil RS: 0.26.

Impedance at rest (mV per rheobase of sinusoidal current):

| Hz | engine Izhikevich (dt 1 ms) | converged Izhikevich (0.005 ms) | Pospischil RS |
|---|---|---|---|
| 0.5 | 3.40 | 3.40 | 16.83 |
| 1 | 3.45 | 3.45 | 17.00 |
| 2 | 3.62 | 3.62 | 17.10 |
| 3 | 3.80 | 3.81 | 17.01 |
| 5 | 4.12 | 4.12 | 16.58 |
| 8 | 4.32 | 4.33 | 15.57 |
| 12 | 4.43 | 4.43 | 13.96 |
| 20 | 4.46 | 4.44 | 10.94 |
| 30 | 4.40 | 4.35 | 8.26 |
| 50 | 4.17 | 4.04 | 5.37 |

- Currents are compared in units of each model's own rheobase (1 s steps); the conductance model is in uA/cm2, the Izhikevich model in its own units.
- The engine and converged Izhikevich runs include the engine's adaptive threshold and homeostasis; the conductance model adapts only through its M current.
- The Izhikevich spike is a reset at 30 mV: its half-width covers the upstroke only, and the engine at dt = 1 ms has no spike shape at all.

## Conductance-based model on AN231E04s

Biological verdict against the converged conductance model on 8 device instances: F-I (steady rate at multiples of the reference rheobase, two-spike tolerance), first ISI at 2x, latency, adaptation and rheobase with the biological limits above, spike half-width within 15 %, coincidence on noise at least 0.70.

| Design | Functions (LUTs) | V bits | Multipliers | Integrators | Op-amps | SARs | Chips per neuron (limited by) | Inter-chip links | Biological | F-I (over allowance) | Rheobase err | Half-width err | Coincidence |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| hh/control/ideal-euler | 8 (8) | 8 | 12 | 5 | 30 | 20 | 8 (one LUT per chip) | 14 | 8/8 | 0.00 | 0.0 % | 1.8 % | 0.95 |
| hh/dynamic/8-bit | 8 (8) | 8 | 12 | 5 | 30 | 20 | 8 (one LUT per chip) | 14 | 0/8 | 9.00 | 13.9 % | 1.8 % | 0.21 |
| hh/m-instant/8-bit | 7 (7) | 8 | 9 | 4 | 24 | 16 | 7 (one LUT per chip) | 12 | 0/8 | 10.00 | 132.7 % | no spike | 0.02 |
| hh/m-instant/mux4-6-bit | 7 (2) | 6 | 9 | 4 | 31 | 11 | 4 (op-amps) | 6 | 0/8 | 10.00 | 139.0 % | no spike | 0.02 |

Assumed for these designs:

- membrane and gates clocked at 100 kHz (forward Euler, h = 0.01 ms)
- SAR conversion and LUT lookup within one tick
- currents scaled to +-500 uA/cm2 and V - E to +-150 mV at full scale
- Multiplier CAM: one operand through an 8-bit SAR
- V distributed to every chip through I/O cells (one link per chip, buffered)
- one LUT addressed as four 64-entry tables (function select in the top two address bits), each function refreshed every fourth tick and held

## Codes

| Design | f_v (Hz) | SYS/CAB div | f_u (Hz) | u Cin/Cint/Cout | a, b realised | v range (mV) | u range | F stage | F error sub / up | stage rheobase | violations |
|---|---|---|---|---|---|---|---|---|---|---|---|
| lut-full/chip-reset | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..35.0 mV, F 173.88 +- 190.12 | 1.287 / 2.38 | 4.571 | 0 |
| lut-full/host-reset | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..35.0 mV, F 173.88 +- 190.12 | 1.287 / 2.38 | 4.571 | 0 |
| lut-split/chip-reset/engine-tuned | 32000.0 | 1/500 | 2461.5 | 1/244/2 | 0.02002, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56 | 0.266 / 322.05 | 4.073 | 0 |
| lut-split/chip-reset/bio-tuned | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56 | 0.266 / 322.05 | 4.073 | 0 |
| lut-split-pwl/chip-reset/engine-tuned | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/chip-reset/bio-tuned | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/host-reset/engine-tuned | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/host-reset/bio-tuned | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/chip-reset/12-bit/engine-tuned | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/chip-reset/12-bit/bio-tuned | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/chip-reset/timed-refractory/engine-tuned | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| lut-split-pwl/chip-reset/timed-refractory/bio-tuned | 32000.0 | 1/500 | 2461.5 | 1/244/2 | 0.02002, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | LUT -92.0..-40.0 mV, F 0.00 +- 18.56; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.266 / 12.20 | 4.073 | 0 |
| pwq/chip-reset/engine-tuned | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | -125.690 + -1.520 v + 1.720 relu(v - -70.8) + 0.040 relu(v - -59.8) + 3.320 relu(v - -38.8) | 15.132 / 92.16 | 4.000 | 0 |
| pwq/chip-reset/bio-tuned | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | -125.690 + -1.520 v + 1.720 relu(v - -70.8) + 0.040 relu(v - -59.8) + 3.320 relu(v - -38.8) | 15.132 / 92.16 | 4.000 | 0 |
| pwl1/chip-reset | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -92.0..35.0 | -5.70 +- 25.41 | -52.620 + -0.680 v + 2.520 relu(v - -55.2) | 9.020 / 184.19 | 4.000 | 0 |

## Layouts not in any decoded design

- analogue input from the host (only the LUT path is measured)
- spike comparator output to the host
- lossy SC integrator (u) sampling the v integrator after its update (two-phase order)
- TransferFunction CAM (8-bit SAR + LUT) inside an integrator loop
- comparator-controlled integrator reset and charge kick on u
- gain-and-offset stage zooming v onto the SAR
- 2 rectifier CAM(s) on v as PWL segments
- 3 rectifier CAM(s) on v as PWL segments
- 1 rectifier CAM(s) on v as PWL segments

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- the host computes the adaptive-threshold offset exactly as the engine does, from the chip's spikes, and writes I - thr through the current DAC once per step (phase-locked)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV, comparator offset 0.78 mV, 300 nV/rtHz noise, the measured integrator leak per section
- the TransferFunction CAM: 8-bit SAR code round((x + 1) / 2 x 255), output round(x 127) / 127; one LUT per chip
- the u section samples v after the v integrator's update in the same tick (u from the new v, as the engine)
- on-chip reset: a comparator-controlled switch resets the v integrator to c and kicks u by d in the detecting tick (ASSUMED layout)
- converged reference: forward Euler at 0.005 ms, refractoriness 2 ms, threshold offset decaying continuously
- biology: Pospischil et al. (2008) parameters as cited from the paper (RS: gL 0.1, EL -70, gNa 50, gKd 5, gM 0.07 mS/cm2, tau_max 1000 ms, VT -56.2 mV; FS: gL 0.15, gKd 10, gM 0, VT -63 mV); PROPOSED references, to be checked against the paper's table
