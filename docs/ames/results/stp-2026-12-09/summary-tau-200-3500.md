# Short-term plasticity on the AN231E04 (SIMULATED)

Reference: `aarnn::plasticity::stp_step` at dt = 1 ms, U 0.2, facilitation tau 200 ms, recovery tau 3500 ms; release over U as the Runner transmits it. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Clocks u / x (Hz) | Functional | Biological | Worst ratio | Release NRMSE max | PPR | Steady state | Recovery tau | Facilitation tau | First release | Saturation | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-jump/16-bit/synced | 83.3 / 66.7 | 8/8 | 8/8 | 0.57 | 1.31 % | 0.16 % | 2.83 % | 2.78 % | 0.28 % | 0.10 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/12-bit/synced | 1000.0 / 66.7 | 8/8 | 8/8 | 0.67 | 1.35 % | 0.21 % | 3.36 % | 2.80 % | 0.47 % | 0.23 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/16-12-bit/synced | 166.7 / 66.7 | 8/8 | 8/8 | 0.58 | 1.35 % | 0.28 % | 2.92 % | 2.81 % | 0.81 % | 0.12 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/12-16-bit/synced | 250.0 / 66.7 | 8/8 | 0/8 | 2.32 | 1.05 % | 0.26 % | 11.58 % | 2.86 % | 0.31 % | 0.15 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/dc/16-bit/synced | 250.0 / 66.7 | 3/8 | 8/8 | 2.95 | 14.77 % | 4.24 % | 1.45 % | 3.48 % | 0.31 % | 1.49 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/dc/12-bit/synced | 83.3 / 66.7 | 0/8 | 0/8 | 2.94 | 14.68 % | 10.09 % | 5.98 % | 12.26 % | 0.73 % | 0.75 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| host-jump/16-bit/synced/no-predict | 83.3 / 66.7 | 0/8 | 0/8 | 4.70 | 23.52 % | 11.13 % | 3.21 % | 2.65 % | 0.27 % | 0.10 % | 0.0011 | 1 (analogue I/O cells) | 0 |
| host-jump/16-bit/free | 2000.0 / 2000.0 | 0/8 | 0/8 | n/a | 107.05 % | 21.85 % | 2239.59 % | inf | 36.37 % | 0.55 % | 0.0000 | 1 (analogue I/O cells) | 2 |
| split/x-on-chip/16-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.59 | 1.33 % | 0.16 % | 2.93 % | 2.76 % | 0.00 % | 0.08 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| split/x-on-chip/12-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.68 | 1.36 % | 0.18 % | 3.39 % | 2.83 % | 0.00 % | 0.12 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| split/u-on-chip/16-bit/synced | 83.3 / - | 8/8 | 8/8 | 0.06 | 0.09 % | 0.07 % | 0.02 % | 0.02 % | 0.30 % | 0.01 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| split/u-on-chip/12-bit/synced | 66.7 / - | 8/8 | 8/8 | 0.16 | 0.16 % | 0.23 % | 0.07 % | 0.08 % | 0.80 % | 0.00 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| depression-only/16-bit/synced | - / 66.7 | 0/8 | 0/8 | inf | 51.90 % | 43.23 % | 8.89 % | 7.38 % | inf | 0.09 % | 0.0000 | 3 (analogue I/O cells) | 0 |
| depression-only/12-bit/synced | - / 66.7 | 0/8 | 0/8 | inf | 52.10 % | 43.42 % | 19.10 % | 6.91 % | inf | 0.22 % | 0.0000 | 3 (analogue I/O cells) | 0 |

Thresholds (PROPOSED): functional per-spike release NRMSE <= 5 % of the engine's per-spike range (floored at 0.1); biological paired-pulse ratio, steady-state release at each regular rate, fitted recovery tau, facilitation tau and first release after silence <= 5 % each. A design with a violation passes nothing.

## The reduced kernel

The digital depression-only kernel (U constant) against the engine on the held-out suite: release NRMSE 51.85 %, PPR 43.21 %, steady state 6.69 %, recovery tau 5.80 %, facilitation tau inf, first release 0.05 % (worst ratio inf). This is the reduction's own departure, before any hardware.

Depression-only designs against the reduced kernel they realise:

| Design | Functional | Biological | Worst ratio | Release NRMSE max | PPR | Steady state | Recovery tau | First release |
|---|---|---|---|---|---|---|---|---|
| depression-only/16-bit/synced | 8/8 | 8/8 | 0.60 | 1.22 % | 0.16 % | 3.01 % | 2.92 % | 0.08 % |
| depression-only/12-bit/synced | 8/8 | 1/8 | 3.49 | 1.85 % | 0.36 % | 17.44 % | 2.84 % | 0.22 % |

## The engine's curves (held-out)

| Rate (Hz) | Steady-state release / U, engine | reduced kernel |
|---|---|---|
| 2 | 0.4471 | 0.4344 |
| 5 | 0.2435 | 0.2272 |
| 10 | 0.1349 | 0.1266 |
| 20 | 0.0700 | 0.0671 |
| 50 | 0.0284 | 0.0279 |

| Interval (ms) | Paired-pulse ratio, engine | reduced kernel |
|---|---|---|
| 10 | 1.4098 | 0.8006 |
| 20 | 1.3811 | 0.8011 |
| 50 | 1.3031 | 0.8029 |
| 100 | 1.1966 | 0.8057 |
| 200 | 1.0500 | 0.8112 |
| 500 | 0.8812 | 0.8268 |
| 1000 | 0.8548 | 0.8502 |

Fitted recovery tau: engine 3688 ms, reduced kernel 3474 ms. Facilitation tau (u kernel): engine 200 ms.

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | input fs | state fs |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-jump/16-bit/synced | u | 83.33 | 384/500 | 12 | 166 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.5 | 0.6459 | 1.0028 |
| host-jump/16-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | 1.4420 | 1.4996 |
| host-jump/12-bit/synced | u | 1000.00 | 32/500 | 1 | 48 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.2 | 0.1920 | 0.8022 |
| host-jump/12-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | 1.1536 | 1.1997 |
| host-jump/16-12-bit/synced | u | 166.67 | 192/500 | 6 | 57 | 99 | 3 | 0.995012 / 0.995017 | 200.2 | 1.5 | 0.5639 | 1.0028 |
| host-jump/16-12-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | 1.4420 | 1.4996 |
| host-jump/12-16-bit/synced | u | 250.00 | 128/500 | 4 | 106 | 248 | 5 | 0.995012 / 0.995014 | 200.1 | 6 | 1.6783 | 4.0110 |
| host-jump/12-16-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 6 | 5.7681 | 5.9985 |
| host-jump/dc/16-bit/synced | u | 250.00 | 128/500 | 4 | 83 | 248 | 5 | 0.995012 / 0.995014 | 200.1 | 1.5 | 0.4255 | 1.3028 |
| host-jump/dc/16-bit/synced | x | 66.67 | 480/500 | 15 | 231 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | 1.4356 | 1.5000 |
| host-jump/dc/12-bit/synced | u | 83.33 | 384/500 | 12 | 131 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 | 0.5307 | 1.0422 |
| host-jump/dc/12-bit/synced | x | 66.67 | 480/500 | 15 | 231 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | 1.1485 | 1.2000 |
| host-jump/16-bit/synced/no-predict | u | 83.33 | 384/500 | 12 | 166 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.5 | 0.6459 | 1.0028 |
| host-jump/16-bit/synced/no-predict | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | 1.4420 | 1.4996 |
| host-jump/16-bit/free | u | 2000.00 | 16/500 | 1 | 31 | 255 | 1 | 0.995012 / 0.992195 | 127.6 | 1.5 | 0.2400 | 1.0028 |
| host-jump/16-bit/free | x | 2000.00 | 16/500 | 1 | 37 | 255 | 1 | 0.999714 / 0.992195 | 127.6 | 1.5 | 0.4311 | 1.4996 |
| split/x-on-chip/16-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | 1.1536 | 1.1997 |
| split/x-on-chip/12-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | 1.1536 | 1.1997 |
| split/u-on-chip/16-bit/synced | u | 83.33 | 384/500 | 12 | 166 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 | 0.5167 | 0.8022 |
| split/u-on-chip/12-bit/synced | u | 66.67 | 480/500 | 15 | 164 | 193 | 15 | 0.995012 / 0.995013 | 200.1 | 1.5 | 0.7906 | 1.0028 |
| depression-only/16-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | 1.1536 | 1.1997 |
| depression-only/12-bit/synced | x | 66.67 | 480/500 | 15 | 232 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 6 | 5.7681 | 5.9985 |

## Violations

- host-jump/16-bit/free: u: per-clock pole 0.997503 needs a ratio outside 1/255..255
- host-jump/16-bit/free: x: per-clock pole 0.999857 needs a ratio outside 1/255..255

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
