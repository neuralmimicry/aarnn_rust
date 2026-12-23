# Soma membrane on the AN231E04, preset IB (SIMULATED)

Reference: the Runner's Izhikevich soma at dt = 1 ms (a 0.02, b 0.2, c -55 mV, d 4, peak 30 mV, refractory 2 ms, two Euler sub-steps, u from the new v) with the adaptive-threshold offset (tau 200 ms, increment 0.5, clamp [-2, 5], homeostasis gain 0.25). Rheobase of the bare model 4.000; stimuli are in rheobase units. Biological reference: the same model converged (0.005 ms). Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Tuned for | Clock (Hz) | Functional | Biological | Worst ratio func / bio | F-I func / bio | First ISI func / bio | Rheobase err bio | Coincidence func / bio | Latency func / bio | Adaptation err bio | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host/engine | both | host | 8/8 | 0/8 | 0.00 / 2.71 | 0.00 / 1.23 | 0.00 / 2.22 | 0.007 | 1.00 / 0.51 | 0.00 / 0.17 | 0.143 | host, 2 sub-steps per step |
| host/fine | both | host | 0/8 | 0/8 | 4.06 / 1.15 | 2.81 / 0.00 | 1.67 / 1.15 | 0.001 | 0.59 / 0.86 | 0.43 / 0.03 | 0.089 | host, 20 sub-steps per step |
| lut-full/chip-reset | both | 2000 | 0/8 | 0/8 | 83.52 / 60.76 | 8.40 / 6.00 | 83.52 / 60.76 | 0.209 | 0.68 / 0.40 | 0.45 / 0.57 | 0.727 | 1 (the chip's one LUT) |
| lut-full/host-reset | both | 8000 | 0/8 | 0/8 | 10.00 / 13.20 | 7.20 / 5.25 | 10.00 / 13.20 | 0.203 | 0.57 / 0.60 | 0.43 / 0.37 | 0.340 | 1 (the chip's one LUT) |
| lut-split/chip-reset | both | 32000 | 0/8 | 0/8 | 2.01 / 2.59 | 0.00 / 1.23 | 0.77 / 2.56 | 0.020 | 0.60 / 0.32 | 0.90 / 0.67 | 0.147 | 1 (the chip's one LUT) |
| lut-split-pwl/chip-reset | both | 2000 | 0/8 | 0/8 | 5.00 / 3.97 | 1.40 / 0.95 | 1.11 / 1.61 | 0.035 | 0.67 / 0.48 | 0.00 / 0.31 | 0.397 | 1 (op-amps) |
| lut-split-pwl/host-reset | both | 2000 | 0/8 | 0/8 | 6.67 / 4.79 | 1.40 / 0.95 | 1.54 / 1.92 | 0.035 | 0.66 / 0.45 | 0.00 / 0.31 | 0.479 | 1 (op-amps) |
| lut-split-pwl/chip-reset/12-bit | both | 2000 | 0/8 | 0/8 | 5.00 / 3.97 | 1.40 / 0.95 | 1.67 / 1.61 | 0.033 | 0.67 / 0.42 | 0.00 / 0.31 | 0.397 | 1 (op-amps) |
| lut-split-pwl/chip-reset/timed-refractory | both | 2000 | 0/8 | 0/8 | 4.55 / 1.99 | 1.40 / 0.95 | 1.11 / 1.61 | 0.035 | 0.67 / 0.48 | 0.00 / 0.31 | 0.199 | 1 (op-amps) |
| pwq/chip-reset | both | 32000 | 0/8 | 0/8 | 6.85 / 6.80 | 3.60 / 2.25 | 6.85 / 6.80 | 0.138 | 0.27 / 0.24 | 2.06 / 1.59 | 0.437 | 1 (op-amps) |
| pwl1/chip-reset | both | 2000 | 0/8 | 0/8 | 3.52 / 3.33 | 2.40 / 2.25 | 3.52 / 2.86 | 0.080 | 0.44 / 0.51 | 1.65 / 0.75 | 0.280 | 2 (op-amps) |

Thresholds (functional / biological): mean rate over each step within one spike, 5 / 10 % (floor 5 Hz) or a shift of the target F-I curve of at most 0.05 / 0.10 rheobase; first ISI within 1 ms + 10 % / 1 ms + 15 %; latency within 2 ms + 5 % / 3 ms + 10 % (F-I, first-ISI and latency columns show the error over its allowance), adaptation index 0.05 / 0.10 and burst fraction 0.10 / 0.15 (steps with at least four ISIs on both sides), ramp rheobase 0.05 / 0.05 rheobases, coincidence on noise (+-2 ms) at least 0.80 / 0.70, pulse responses differing 10 / 10 %, rebound spikes 0 / 1, u at a rail 1.0 / 1.0 per mille of ticks. The worst ratio is the largest metric over its threshold (below 1 passes).

## Recommendation

No on-chip design passes the biological verdict on every held-out instance, so none is recommended; the soma stays on the host. The closest is pwl1/chip-reset (biological 0/8, functional 0/8).

## Engine against biology (references only, no device)

| Measure | engine Izhikevich (dt 1 ms) | converged Izhikevich (0.005 ms) |
|---|---|---|
| rheobase (own units) | 2.652 model units | 2.653 model units |
| steady rate at 1.1x rheobase (Hz) | 0.0 | 0.0 |
| steady rate at 1.5x rheobase (Hz) | 4.0 | 4.0 |
| steady rate at 2x rheobase (Hz) | 12.0 | 10.0 |
| steady rate at 3x rheobase (Hz) | 16.0 | 18.0 |
| steady rate at 4x rheobase (Hz) | 24.0 | 24.0 |
| initial rate at 2x (Hz) | 15.2 | 200.6 |
| adaptation index at 2x | 0.18 | 0.90 |
| burst ISI fraction at 2x | 0.00 | 0.09 |
| first-spike latency at 1.5x (ms) | 9.5 | 9.0 |
| first-spike latency at 3x (ms) | 4.5 | 4.2 |
| spike half-width (ms) | n/a | 0.174 |
| PRC at 1.5x: min / max advance | -0.025 / 0.505 | -0.015 / 0.511 |
| PRC type | type II (early pulses delay the next spike) | type I (advances only) |
| subthreshold resonance (Hz), Q | 20.0, 1.31 | 20.0, 1.31 |
| rebound spikes after -1x / -3x for 500 ms | 0 / 0 | 0 / 0 |
| rate on noise (1.2 +- 0.6 rheobase, Hz) | 8.0 | 8.0 |

- Spike coincidence on the same noise, engine Izhikevich (dt 1 ms) vs converged Izhikevich (0.005 ms): 0.65.

Impedance at rest (mV per rheobase of sinusoidal current):

| Hz | engine Izhikevich (dt 1 ms) | converged Izhikevich (0.005 ms) |
|---|---|---|
| 0.5 | 3.40 | 3.40 |
| 1 | 3.45 | 3.45 |
| 2 | 3.62 | 3.62 |
| 3 | 3.80 | 3.81 |
| 5 | 4.12 | 4.12 |
| 8 | 4.32 | 4.33 |
| 12 | 4.43 | 4.43 |
| 20 | 4.46 | 4.44 |
| 30 | 4.40 | 4.35 |
| 50 | 4.17 | 4.04 |

- Currents are compared in units of each model's own rheobase (1 s steps); the conductance model is in uA/cm2, the Izhikevich model in its own units.
- The engine and converged Izhikevich runs include the engine's adaptive threshold and homeostasis; the conductance model adapts only through its M current.
- The Izhikevich spike is a reset at 30 mV: its half-width covers the upstroke only, and the engine at dt = 1 ms has no spike shape at all.
- No conductance-based reference is matched to the IB preset in this harness (RS and FS only); the biological verdict there is against the converged Izhikevich model alone.

## Codes

| Design | f_v (Hz) | SYS/CAB div | f_u (Hz) | u Cin/Cint/Cout | a, b realised | v range (mV) | u range | F stage | F error sub / up | stage rheobase | violations |
|---|---|---|---|---|---|---|---|---|---|---|---|
| lut-full/chip-reset | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..35.0 mV, F 173.88 +- 190.12 | 1.358 / 2.34 | 4.581 | 0 |
| lut-full/host-reset | 8000.0 | 4/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..35.0 mV, F 173.88 +- 190.12 | 1.358 / 2.34 | 4.581 | 0 |
| lut-split/chip-reset | 32000.0 | 1/500 | 2461.5 | 1/244/2 | 0.02002, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..-40.0 mV, F 0.00 +- 23.44 | 0.328 / 321.94 | 4.095 | 0 |
| lut-split-pwl/chip-reset | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..-40.0 mV, F 0.00 +- 23.44; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.328 / 12.31 | 4.095 | 0 |
| lut-split-pwl/host-reset | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..-40.0 mV, F 0.00 +- 23.44; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.328 / 12.31 | 4.095 | 0 |
| lut-split-pwl/chip-reset/12-bit | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..-40.0 mV, F 0.00 +- 23.44; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.328 / 12.31 | 4.095 | 0 |
| lut-split-pwl/chip-reset/timed-refractory | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | LUT -94.0..-40.0 mV, F 0.00 +- 23.44; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.328 / 12.31 | 4.095 | 0 |
| pwq/chip-reset | 32000.0 | 1/500 | 2461.5 | 1/244/2 | 0.02002, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | -135.560 + -1.640 v + 1.840 relu(v - -71.5) + 0.040 relu(v - -59.8) + 3.120 relu(v - -40.0) | 15.132 / 102.01 | 4.000 | 0 |
| pwl1/chip-reset | 2000.0 | 16/500 | 2000.0 | 1/198/2 | 0.02001, 0.20000 | -94.0..35.0 | -5.90 +- 25.81 | -60.750 + -0.800 v + 2.520 relu(v - -56.8) | 9.500 / 192.14 | 4.000 | 0 |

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
