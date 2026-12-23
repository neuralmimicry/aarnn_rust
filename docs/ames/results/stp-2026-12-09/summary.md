# Short-term plasticity on the AN231E04 (SIMULATED)

Reference: `aarnn::plasticity::stp_step` at dt = 1 ms, U 0.2, facilitation tau 200 ms, recovery tau 800 ms; release over U as the Runner transmits it. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Clocks u / x (Hz) | Functional | Biological | Worst ratio | Release NRMSE max | PPR | Steady state | Recovery tau | Facilitation tau | First release | Saturation | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-jump/16-bit/synced | 125.0 / 66.7 | 8/8 | 8/8 | 0.19 | 0.95 % | 0.12 % | 0.62 % | 0.86 % | 0.34 % | 0.07 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/12-bit/synced | 83.3 / 66.7 | 8/8 | 8/8 | 0.26 | 1.32 % | 0.23 % | 0.86 % | 0.73 % | 0.62 % | 0.19 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/16-12-bit/synced | 83.3 / 66.7 | 8/8 | 8/8 | 0.25 | 1.26 % | 0.24 % | 0.68 % | 0.94 % | 0.64 % | 0.19 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/12-16-bit/synced | 125.0 / 66.7 | 8/8 | 8/8 | 0.18 | 0.92 % | 0.18 % | 0.78 % | 0.87 % | 0.32 % | 0.05 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/dc/16-bit/synced | 250.0 / 66.7 | 7/8 | 8/8 | 1.20 | 5.98 % | 0.93 % | 0.63 % | 0.53 % | 0.29 % | 0.62 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/dc/12-bit/synced | 125.0 / 66.7 | 5/8 | 8/8 | 1.55 | 7.74 % | 1.01 % | 1.26 % | 1.39 % | 0.79 % | 0.94 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/16-bit/synced/no-predict | 250.0 / 250.0 | 0/8 | 8/8 | 2.19 | 10.95 % | 0.86 % | 1.00 % | 1.01 % | 0.29 % | 0.03 % | 0.0001 | 1 (analogue I/O cells) | 0 |
| host-jump/16-bit/free | 2000.0 / 2000.0 | 0/8 | 0/8 | n/a | 98.35 % | 6.37 % | 444.76 % | inf | 36.36 % | 0.55 % | 0.0000 | 1 (analogue I/O cells) | 2 |
| split/x-on-chip/16-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.23 | 1.14 % | 0.07 % | 0.92 % | 0.81 % | 0.00 % | 0.03 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| split/x-on-chip/12-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.26 | 1.31 % | 0.10 % | 0.90 % | 0.99 % | 0.00 % | 0.07 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| split/u-on-chip/16-bit/synced | 250.0 / - | 8/8 | 8/8 | 0.06 | 0.25 % | 0.08 % | 0.06 % | 0.11 % | 0.30 % | 0.02 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| split/u-on-chip/12-bit/synced | 125.0 / - | 8/8 | 8/8 | 0.10 | 0.50 % | 0.22 % | 0.08 % | 0.28 % | 0.30 % | 0.20 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| depression-only/16-bit/synced | - / 66.7 | 0/8 | 0/8 | inf | 62.62 % | 43.23 % | 19.84 % | 14.92 % | inf | 0.10 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| depression-only/12-bit/synced | - / 66.7 | 0/8 | 0/8 | inf | 62.65 % | 43.24 % | 19.82 % | 14.95 % | inf | 0.14 % | 0.0000 | 3 (analogue I/O cells) | 0 |

Thresholds (PROPOSED): functional per-spike release NRMSE <= 5 % of the engine's per-spike range (floored at 0.1); biological paired-pulse ratio, steady-state release at each regular rate, fitted recovery tau, facilitation tau and first release after silence <= 5 % each. A design with a violation passes nothing.

## The reduced kernel

The digital depression-only kernel (U constant) against the engine on the held-out suite: release NRMSE 62.58 %, PPR 43.21 %, steady state 19.39 %, recovery tau 14.51 %, facilitation tau inf, first release 0.09 % (worst ratio inf). This is the reduction's own departure, before any hardware.

Depression-only designs against the reduced kernel they realise:

| Design | Functional | Biological | Worst ratio | Release NRMSE max | PPR | Steady state | Recovery tau | First release |
|---|---|---|---|---|---|---|---|---|
| depression-only/16-bit/synced | 8/8 | 8/8 | 0.15 | 0.77 % | 0.07 % | 0.74 % | 0.74 % | 0.02 % |
| depression-only/12-bit/synced | 8/8 | 8/8 | 0.18 | 0.89 % | 0.11 % | 0.82 % | 0.89 % | 0.07 % |

## The engine's curves (held-out)

| Rate (Hz) | Steady-state release / U, engine | reduced kernel |
|---|---|---|
| 2 | 0.8589 | 0.8130 |
| 5 | 0.7094 | 0.5870 |
| 10 | 0.4958 | 0.3997 |
| 20 | 0.2875 | 0.2438 |
| 50 | 0.1223 | 0.1124 |

| Interval (ms) | Paired-pulse ratio, engine | reduced kernel |
|---|---|---|
| 10 | 1.4132 | 0.8025 |
| 20 | 1.3877 | 0.8050 |
| 50 | 1.3183 | 0.8122 |
| 100 | 1.2234 | 0.8237 |
| 200 | 1.0933 | 0.8446 |
| 500 | 0.9524 | 0.8936 |
| 1000 | 0.9489 | 0.9438 |

Fitted recovery tau: engine 928 ms, reduced kernel 794 ms. Facilitation tau (u kernel): engine 200 ms.

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | input fs | state fs |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-jump/16-bit/synced | u | 125.00 | 256/500 | 8 | 129 | 221 | 9 | 0.995012 / 0.995014 | 200.1 | 6 | 2.2558 | 4.0110 |
| host-jump/16-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 6 | 5.7621 | 5.9950 |
| host-jump/12-bit/synced | u | 83.33 | 384/500 | 12 | 166 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 | 0.5167 | 0.8022 |
| host-jump/12-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 1.2 | 1.1524 | 1.1990 |
| host-jump/16-12-bit/synced | u | 83.33 | 384/500 | 12 | 166 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 | 0.5167 | 0.8022 |
| host-jump/16-12-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 1.2 | 1.1524 | 1.1990 |
| host-jump/12-16-bit/synced | u | 125.00 | 256/500 | 8 | 129 | 221 | 9 | 0.995012 / 0.995014 | 200.1 | 3 | 1.1279 | 2.0055 |
| host-jump/12-16-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 3 | 2.8811 | 2.9975 |
| host-jump/dc/16-bit/synced | u | 250.00 | 128/500 | 4 | 83 | 248 | 5 | 0.995012 / 0.995014 | 200.1 | 1.5 | 0.4255 | 1.3028 |
| host-jump/dc/16-bit/synced | x | 66.67 | 480/500 | 15 | 204 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 1.5 | 1.4127 | 1.5000 |
| host-jump/dc/12-bit/synced | u | 125.00 | 256/500 | 8 | 102 | 221 | 9 | 0.995012 / 0.995014 | 200.1 | 1.5 | 0.5757 | 1.3028 |
| host-jump/dc/12-bit/synced | x | 66.67 | 480/500 | 15 | 204 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 1.5 | 1.4127 | 1.5000 |
| host-jump/16-bit/synced/no-predict | u | 250.00 | 128/500 | 4 | 106 | 248 | 5 | 0.995012 / 0.995014 | 200.1 | 1.2 | 0.3357 | 0.8022 |
| host-jump/16-bit/synced/no-predict | x | 250.00 | 128/500 | 4 | 90 | 201 | 1 | 0.998751 / 0.998750 | 799.6 | 1.2 | 0.5340 | 1.1990 |
| host-jump/16-bit/free | u | 2000.00 | 16/500 | 1 | 31 | 255 | 1 | 0.995012 / 0.992195 | 127.6 | 1.5 | 0.2400 | 1.0028 |
| host-jump/16-bit/free | x | 2000.00 | 16/500 | 1 | 37 | 255 | 1 | 0.998751 / 0.992195 | 127.6 | 1.5 | 0.4312 | 1.4987 |
| split/x-on-chip/16-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 3 | 2.8811 | 2.9975 |
| split/x-on-chip/12-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 1.5 | 1.4405 | 1.4987 |
| split/u-on-chip/16-bit/synced | u | 250.00 | 128/500 | 4 | 106 | 248 | 5 | 0.995012 / 0.995014 | 200.1 | 1.5 | 0.4196 | 1.0028 |
| split/u-on-chip/12-bit/synced | u | 125.00 | 256/500 | 8 | 129 | 221 | 9 | 0.995012 / 0.995014 | 200.1 | 1.2 | 0.4512 | 0.8022 |
| depression-only/16-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 3 | 2.8811 | 2.9975 |
| depression-only/12-bit/synced | x | 66.67 | 480/500 | 15 | 209 | 213 | 4 | 0.998751 / 0.998751 | 800.3 | 1.5 | 1.4405 | 1.4987 |

## Violations

- host-jump/16-bit/free: u: per-clock pole 0.997503 needs a ratio outside 1/255..255
- host-jump/16-bit/free: x: per-clock pole 0.999375 needs a ratio outside 1/255..255

## Parts

| Design | Decoded or measured | ASSUMED | Digital on the host |
|---|---|---|---|
| host-jump/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| host-jump/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| host-jump/16-12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| host-jump/12-16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| host-jump/dc/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks; sections settled at rest before the run (host warm-up) | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); DC baseline deposits (1 - d) U into u and (1 - d) into x every step; decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| host-jump/dc/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks; sections settled at rest before the run (host warm-up) | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); DC baseline deposits (1 - d) U into u and (1 - d) into x every step; decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| host-jump/16-bit/synced/no-predict | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); decay-weighted block sums for a decimated section (one multiply-add per step) |
| host-jump/16-bit/free | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed); free-running host writes (25 us measured latency) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path) | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); jump deposits: rel out of x, U (1 - u) into u (one multiply-add); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| split/x-on-chip/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); u: one multiply-add per step and the jump U (1 - u) at a spike (exact); decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| split/x-on-chip/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); u: one multiply-add per step and the jump U (1 - u) at a spike (exact); decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| split/u-on-chip/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); x: one multiply-add per step, minus rel at a spike; jump deposit U (1 - u) into u; decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| split/u-on-chip/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply); x: one multiply-add per step, minus rel at a spike; jump deposit U (1 - u) into u; decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| depression-only/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = U x at a spike, from the last x read decayed one step (one multiply); deposit rel into x; decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |
| depression-only/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | release rel = U x at a spike, from the last x read decayed one step (one multiply); deposit rel into x; decay-weighted block sums for a decimated section (one multiply-add per step); bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section) |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12- and 16-bit converters are ASSUMED external parts
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound, clipped to 0-4)
- the host reads each section at the end of the step; at the next step it decays the reads one step, computes the release and writes the jumps (the engine's order: the release uses the state after the previous step, decayed). A write reaches its section at the section's next tick, half a step (or half a step after the block) later
- a dc section is settled at rest before the run (the host holds the baseline write for more than five time constants)
- the reference is aarnn::plasticity::stp_step from the Runner's initial state (u = U, x = 1), its release divided by U as the Runner transmits it
