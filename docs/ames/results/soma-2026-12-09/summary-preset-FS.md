# Soma membrane on the AN231E04, preset FS (SIMULATED)

Reference: the Runner's Izhikevich soma at dt = 1 ms (a 0.1, b 0.2, c -65 mV, d 2, peak 30 mV, refractory 2 ms, two Euler sub-steps, u from the new v) with the adaptive-threshold offset (tau 200 ms, increment 0.5, clamp [-2, 5], homeostasis gain 0.25). Rheobase of the bare model 4.000; stimuli are in rheobase units. Biological reference: the same model converged (0.005 ms). Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Tuned for | Clock (Hz) | Functional | Biological | Worst ratio func / bio | F-I func / bio | First ISI func / bio | Rheobase err bio | Coincidence func / bio | Latency func / bio | Adaptation err bio | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host/engine | both | host | 8/8 | 0/8 | 0.00 / 3.64 | 0.00 / 3.64 | 0.00 / 1.98 | 0.007 | 1.00 / 0.49 | 0.00 / 0.25 | 0.358 | host, 2 sub-steps per step |
| host/fine | both | host | 0/8 | 0/8 | 10.20 / 3.27 | 10.20 / 0.39 | 2.00 / 1.20 | 0.001 | 0.60 / 0.94 | 0.40 / 0.03 | 0.327 | host, 20 sub-steps per step |
| lut-full/chip-reset | both | 2000 | 0/8 | 0/8 | 192.00 / 149.24 | 4.00 / 3.25 | 192.00 / 149.24 | 0.211 | 0.66 / 0.41 | 0.81 / 0.77 | 0.360 | 1 (the chip's one LUT) |
| lut-full/host-reset | both | 2000 | 0/8 | 0/8 | 192.00 / 149.24 | 4.00 / 3.25 | 192.00 / 149.24 | 0.211 | 0.66 / 0.45 | 0.81 / 0.77 | 0.525 | 1 (the chip's one LUT) |
| lut-split/chip-reset/engine-tuned | engine | 32000 | 0/8 | 0/8 | 2.72 / 4.11 | 1.59 / 4.11 | 2.00 / 3.99 | 0.030 | 0.69 / 0.31 | 0.90 / 0.77 | 0.307 | 1 (the chip's one LUT) |
| lut-split/chip-reset/bio-tuned | biology | 8000 | 0/8 | 0/8 | 4.26 / 4.31 | 1.90 / 4.24 | 2.50 / 4.31 | 0.029 | 0.63 / 0.25 | 0.90 / 0.80 | 0.299 | 1 (the chip's one LUT) |
| lut-split-pwl/chip-reset/engine-tuned | engine | 2000 | 0/8 | 0/8 | 2.99 / 2.92 | 2.99 / 2.68 | 1.60 / 1.75 | 0.040 | 0.78 / 0.49 | 0.43 / 0.38 | 0.292 | 1 (op-amps) |
| lut-split-pwl/chip-reset/bio-tuned | biology | 8000 | 0/8 | 6/8 | 8.84 / 1.41 | 8.84 / 0.82 | 2.00 / 1.41 | 0.038 | 0.62 / 0.81 | 0.40 / 0.16 | 0.034 | 1 (op-amps) |
| lut-split-pwl/host-reset/engine-tuned | engine | 2000 | 0/8 | 0/8 | 4.00 / 2.73 | 2.86 / 2.73 | 1.60 / 1.98 | 0.040 | 0.78 / 0.49 | 0.43 / 0.38 | 0.221 | 1 (op-amps) |
| lut-split-pwl/host-reset/bio-tuned | biology | 8000 | 0/8 | 3/8 | 8.84 / 1.41 | 8.84 / 1.04 | 1.88 / 1.41 | 0.038 | 0.60 / 0.83 | 0.40 / 0.16 | 0.049 | 1 (op-amps) |
| lut-split-pwl/chip-reset/12-bit/engine-tuned | engine | 2000 | 0/8 | 0/8 | 2.99 / 2.92 | 2.99 / 2.68 | 1.60 / 1.75 | 0.039 | 0.73 / 0.51 | 0.43 / 0.38 | 0.292 | 1 (op-amps) |
| lut-split-pwl/chip-reset/12-bit/bio-tuned | biology | 8000 | 0/8 | 6/8 | 8.84 / 1.41 | 8.84 / 0.82 | 2.00 / 1.41 | 0.038 | 0.62 / 0.83 | 0.40 / 0.16 | 0.042 | 1 (op-amps) |
| lut-split-pwl/chip-reset/timed-refractory/engine-tuned | engine | 2000 | 0/8 | 0/8 | 2.99 / 2.92 | 2.99 / 2.68 | 1.60 / 1.75 | 0.040 | 0.78 / 0.49 | 0.43 / 0.38 | 0.292 | 1 (op-amps) |
| lut-split-pwl/chip-reset/timed-refractory/bio-tuned | biology | 32000 | 0/8 | 3/8 | 11.84 / 3.41 | 11.84 / 0.50 | 2.00 / 1.32 | 0.039 | 0.56 / 0.82 | 0.47 / 0.09 | 0.341 | 1 (op-amps) |
| pwq/chip-reset | both | 32000 | 0/8 | 0/8 | 8.00 / 6.67 | 5.71 / 3.02 | 7.20 / 6.16 | 0.060 | 0.35 / 0.10 | 2.42 / 1.86 | 0.341 | 1 (op-amps) |
| pwl1/chip-reset | both | 2000 | 0/8 | 0/8 | 11.75 / 3.33 | 11.75 / 1.63 | 2.50 / 1.41 | 0.044 | 0.27 / 0.49 | 2.02 / 0.91 | 0.292 | 2 (op-amps) |

Thresholds (functional / biological): mean rate over each step within one spike, 5 / 10 % (floor 5 Hz) or a shift of the target F-I curve of at most 0.05 / 0.10 rheobase; first ISI within 1 ms + 10 % / 1 ms + 15 %; latency within 2 ms + 5 % / 3 ms + 10 % (F-I, first-ISI and latency columns show the error over its allowance), adaptation index 0.05 / 0.10 and burst fraction 0.10 / 0.15 (steps with at least four ISIs on both sides), ramp rheobase 0.05 / 0.05 rheobases, coincidence on noise (+-2 ms) at least 0.80 / 0.70, pulse responses differing 10 / 10 %, rebound spikes 0 / 1, u at a rail 1.0 / 1.0 per mille of ticks. The worst ratio is the largest metric over its threshold (below 1 passes).

## Recommendation

No on-chip design passes the biological verdict on every held-out instance, so none is recommended; the soma stays on the host. The closest is lut-split-pwl/chip-reset/12-bit/bio-tuned (biological 6/8, functional 0/8).

## Engine against biology (references only, no device)

Conductance-based reference: Pospischil FS. Pospischil et al. (2008) Biol Cybern 99:427, fast-spiking cell, no M current (values as cited; verify against the paper's table).

| Measure | engine Izhikevich (dt 1 ms) | converged Izhikevich (0.005 ms) | Pospischil FS |
|---|---|---|---|
| rheobase (own units) | 3.286 model units | 3.272 model units | 1.494 uA/cm2 |
| steady rate at 1.1x rheobase (Hz) | 0.0 | 0.0 | 22.0 |
| steady rate at 1.5x rheobase (Hz) | 10.0 | 10.0 | 50.0 |
| steady rate at 2x rheobase (Hz) | 24.0 | 24.0 | 76.0 |
| steady rate at 3x rheobase (Hz) | 42.0 | 46.0 | 116.0 |
| steady rate at 4x rheobase (Hz) | 72.0 | 100.0 | 146.0 |
| initial rate at 2x (Hz) | 62.5 | 94.9 | 76.3 |
| adaptation index at 2x | 0.47 | 0.60 | -0.00 |
| burst ISI fraction at 2x | 0.00 | 0.00 | 0.00 |
| first-spike latency at 1.5x (ms) | 8.5 | 7.3 | 15.1 |
| first-spike latency at 3x (ms) | 4.5 | 3.5 | 5.7 |
| spike half-width (ms) | n/a | 0.176 | 0.571 |
| PRC at 1.5x: min / max advance | -0.010 / 0.627 | -0.007 / 0.647 | 0.003 / 0.101 |
| PRC type | type I (advances only) | type I (advances only) | type I (advances only) |
| subthreshold resonance (Hz), Q | 30.0, 1.24 | 30.0, 1.23 | 0.5, 1.00 |
| rebound spikes after -1x / -3x for 500 ms | 0 / 0 | 0 / 0 | 0 / 0 |
| rate on noise (1.2 +- 0.6 rheobase, Hz) | 14.0 | 14.6 | 36.2 |

- Spike coincidence on the same noise, engine Izhikevich (dt 1 ms) vs converged Izhikevich (0.005 ms): 0.76.
- Spike coincidence on the same noise, engine Izhikevich (dt 1 ms) vs Pospischil FS: 0.13.
- Spike coincidence on the same noise, converged Izhikevich (0.005 ms) vs Pospischil FS: 0.18.

Impedance at rest (mV per rheobase of sinusoidal current):

| Hz | engine Izhikevich (dt 1 ms) | converged Izhikevich (0.005 ms) | Pospischil FS |
|---|---|---|---|
| 0.5 | 4.19 | 4.17 | 9.97 |
| 1 | 4.19 | 4.18 | 9.96 |
| 2 | 4.20 | 4.19 | 9.93 |
| 3 | 4.22 | 4.20 | 9.89 |
| 5 | 4.29 | 4.27 | 9.76 |
| 8 | 4.39 | 4.39 | 9.45 |
| 12 | 4.59 | 4.59 | 8.91 |
| 20 | 4.94 | 4.93 | 7.64 |
| 30 | 5.18 | 5.14 | 6.21 |
| 50 | 5.16 | 5.01 | 4.31 |

- Currents are compared in units of each model's own rheobase (1 s steps); the conductance model is in uA/cm2, the Izhikevich model in its own units.
- The engine and converged Izhikevich runs include the engine's adaptive threshold and homeostasis; the conductance model adapts only through its M current.
- The Izhikevich spike is a reset at 30 mV: its half-width covers the upstroke only, and the engine at dt = 1 ms has no spike shape at all.

## Conductance-based model on AN231E04s

Biological verdict against the converged conductance model on 8 device instances: F-I (steady rate at multiples of the reference rheobase, two-spike tolerance), first ISI at 2x, latency, adaptation and rheobase with the biological limits above, spike half-width within 15 %, coincidence on noise at least 0.70.

| Design | Functions (LUTs) | V bits | Multipliers | Integrators | Op-amps | SARs | Chips per neuron (limited by) | Inter-chip links | Biological | F-I (over allowance) | Rheobase err | Half-width err | Coincidence |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| hh/control/ideal-euler | 6 (6) | 8 | 10 | 4 | 25 | 16 | 6 (one LUT per chip) | 10 | 8/8 | 0.00 | 0.0 % | 2.0 % | 0.96 |
| hh/dynamic/8-bit | 6 (6) | 8 | 10 | 4 | 25 | 16 | 6 (one LUT per chip) | 10 | 0/8 | 3.14 | 23.2 % | 2.0 % | 0.23 |
| hh/m-instant/8-bit | 5 (5) | 8 | 7 | 3 | 19 | 12 | 5 (one LUT per chip) | 8 | 0/8 | 10.00 | 245.9 % | no spike | 0.00 |
| hh/m-instant/mux4-6-bit | 5 (2) | 6 | 7 | 3 | 24 | 9 | 3 (op-amps) | 4 | 0/8 | 10.00 | 206.7 % | no spike | 0.00 |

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
| lut-full/chip-reset | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | LUT -89.0..35.0 mV, F 173.88 +- 190.12 | 1.162 / 2.31 | 4.622 | 0 |
| lut-full/host-reset | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | LUT -89.0..35.0 mV, F 173.88 +- 190.12 | 1.162 / 2.31 | 4.622 | 0 |
| lut-split/chip-reset/engine-tuned | 32000.0 | 1/500 | 10666.7 | 1/211/2 | 0.10017, 0.20000 | -89.0..35.0 | -5.40 +- 24.80 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25 | 0.241 / 322.03 | 4.066 | 0 |
| lut-split/chip-reset/bio-tuned | 8000.0 | 4/500 | 8000.0 | 2/237/3 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 18.60 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25 | 0.241 / 322.03 | 4.066 | 0 |
| lut-split-pwl/chip-reset/engine-tuned | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/chip-reset/bio-tuned | 8000.0 | 4/500 | 8000.0 | 2/237/3 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 18.60 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/host-reset/engine-tuned | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/host-reset/bio-tuned | 8000.0 | 4/500 | 8000.0 | 2/237/3 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 18.60 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/chip-reset/12-bit/engine-tuned | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/chip-reset/12-bit/bio-tuned | 8000.0 | 4/500 | 8000.0 | 2/237/3 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 18.60 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/chip-reset/timed-refractory/engine-tuned | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| lut-split-pwl/chip-reset/timed-refractory/bio-tuned | 32000.0 | 1/500 | 10666.7 | 1/211/2 | 0.10017, 0.20000 | -89.0..35.0 | -5.40 +- 24.80 | LUT -89.0..-40.0 mV, F 0.00 +- 16.25; relu(-40.0 mV) x 3.200; relu(-5.0 mV) x 2.800 | 0.241 / 12.22 | 4.066 | 0 |
| pwq/chip-reset | 32000.0 | 1/500 | 10666.7 | 1/211/2 | 0.10017, 0.20000 | -89.0..35.0 | -5.40 +- 24.80 | -112.810 + -1.360 v + 1.560 relu(v - -69.8) + 0.040 relu(v - -59.8) + 3.680 relu(v - -36.5) | 15.132 / 75.69 | 4.000 | 0 |
| pwl1/chip-reset | 2000.0 | 16/500 | 2000.0 | 12/247/13 | 0.10001, 0.20000 | -89.0..35.0 | -5.40 +- 13.43 | -41.980 + -0.520 v + 2.600 relu(v - -52.8) | 8.460 / 168.43 | 4.000 | 0 |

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
