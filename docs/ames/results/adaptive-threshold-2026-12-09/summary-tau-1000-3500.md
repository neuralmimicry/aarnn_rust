# Adaptive threshold and rate homeostasis on the AN231E04 (SIMULATED)

Reference: the Runner's decay, `izh_transition` and record phases at dt = 1 ms, threshold tau 1000 ms, increment 0.5, clamp [-2, 5], homeostasis tau 3500 ms, gain 0.25, target 3 Hz; closed loop with the Izhikevich neuron (a 0.02, b 0.2, c -65, d 8). Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Clocks (Hz) | Functional | Biological | Worst ratio | Offset NRMSE max | Kernel peak | Kernel tau | Set-point | Homeo tau | Clamp occ. | CL rate | CL adapt | CL late rate | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| cascade/12-bit | 66.7 / 66.7 | 0/8 | 0/8 | n/a | 10.13 % | 0.01 % | 27.14 % | 12.73 % | 49.18 % | 0.762 | 3.53 % | 7.57 % | 7.57 % | 1 (analogue I/O cells) | 2 |
| cascade/12-bit/synced | 66.7 / 66.7 | 0/8 | 0/8 | 15.26 | 10.38 % | 1.72 % | 28.59 % | 12.95 % | 72.96 % | 0.763 | 3.53 % | 7.61 % | 7.57 % | 1 (analogue I/O cells) | 0 |
| cascade/16-bit/synced | 66.7 / 66.7 | 0/8 | 0/8 | 15.26 | 10.17 % | 0.01 % | 13.56 % | 12.70 % | 12.55 % | 0.763 | 3.53 % | 7.57 % | 7.57 % | 1 (analogue I/O cells) | 0 |
| cascade/clamp/12-bit/synced | 125.0 / 66.7 | 8/8 | 0/8 | 9.90 | 3.06 % | 0.95 % | 27.35 % | 1.16 % | 49.49 % | 0.054 | 2.23 % | 1.76 % | 1.38 % | 1 (analogue I/O cells) | 0 |
| cascade/clamp/16-bit/synced | 166.7 / 66.7 | 8/8 | 5/8 | 1.71 | 1.16 % | 0.02 % | 2.77 % | 1.06 % | 8.53 % | 0.010 | 2.18 % | 1.78 % | 1.41 % | 1 (analogue I/O cells) | 0 |
| cascade/clamp/16-bit/synced/no-predict | 250.0 / 66.7 | 8/8 | 0/8 | 2.18 | 2.82 % | 0.35 % | 2.31 % | 0.78 % | 5.40 % | 0.109 | 2.11 % | 1.06 % | 1.19 % | 1 (analogue I/O cells) | 0 |
| parallel/host-sum/12-bit/synced | 250.0 / 66.7 | 0/8 | 0/8 | 15.26 | 9.80 % | 2.98 % | 5.12 % | 12.42 % | 8.66 % | 0.763 | 3.52 % | 7.57 % | 7.57 % | 1 (analogue I/O cells) | 0 |
| parallel/host-sum/16-bit/synced | 66.7 / 66.7 | 0/8 | 0/8 | 15.26 | 10.16 % | 0.00 % | 2.76 % | 12.72 % | 3.39 % | 0.763 | 3.53 % | 7.57 % | 7.57 % | 1 (analogue I/O cells) | 0 |
| parallel/clamp/12-bit/synced | 66.7 / 66.7 | 1/8 | 0/8 | 3.60 | 6.05 % | 0.00 % | 3.68 % | 2.93 % | 4.36 % | 0.180 | 2.51 % | 0.99 % | 0.76 % | 1 (analogue I/O cells) | 0 |
| parallel/clamp/8-16-bit/synced | 66.7 / 66.7 | 2/8 | 0/8 | 3.64 | 6.38 % | 0.00 % | 2.51 % | 3.29 % | 3.22 % | 0.182 | 2.93 % | 3.69 % | 3.69 % | 1 (analogue I/O cells) | 0 |
| parallel/clamp/16-bit/synced | 66.7 / 66.7 | 1/8 | 0/8 | 3.60 | 6.05 % | 0.00 % | 2.74 % | 2.83 % | 3.23 % | 0.180 | 2.48 % | 0.93 % | 0.64 % | 1 (analogue I/O cells) | 0 |
| parallel/analogue-sum/16-bit/synced | 66.7 / 66.7 | 0/8 | 0/8 | 15.23 | 10.27 % | 0.85 % | 2.21 % | 12.74 % | 3.11 % | 0.762 | 3.53 % | 7.57 % | 7.57 % | 2 (op-amps) | 0 |
| parallel/analogue-sum/clamp/16-bit/synced | 125.0 / 66.7 | 8/8 | 0/8 | 3.68 | 3.36 % | 1.60 % | 1.48 % | 2.46 % | 3.47 % | 0.184 | 2.68 % | 1.17 % | 0.76 % | 2 (op-amps) | 0 |
| parallel/analogue-sum/clamp/8-16-bit/synced | 166.7 / 66.7 | 8/8 | 0/8 | 3.41 | 3.13 % | 1.98 % | 3.49 % | 3.14 % | 3.06 % | 0.170 | 2.20 % | 1.37 % | 1.37 % | 2 (op-amps) | 0 |
| split/12-bit | 66.7 | 0/8 | 0/8 | n/a | 10.19 % | 0.00 % | 27.10 % | 12.73 % | 44.66 % | 0.762 | 3.53 % | 7.57 % | 7.57 % | 3 (analogue I/O cells) | 1 |
| split/clamp/12-bit | 66.7 | 0/8 | 0/8 | n/a | 4.58 % | 0.00 % | 26.95 % | 1.80 % | 43.86 % | 0.053 | 2.31 % | 1.80 % | 1.42 % | 3 (analogue I/O cells) | 1 |
| split/clamp/12-bit/synced | 83.3 | 8/8 | 0/8 | 8.75 | 3.03 % | 0.00 % | 26.29 % | 0.82 % | 43.75 % | 0.012 | 1.98 % | 1.78 % | 1.41 % | 3 (analogue I/O cells) | 0 |
| split/clamp/16-bit/synced | 125.0 | 8/8 | 7/8 | 1.20 | 1.11 % | 0.65 % | 2.08 % | 0.89 % | 6.01 % | 0.004 | 1.91 % | 1.36 % | 1.36 % | 3 (analogue I/O cells) | 0 |
| split/clamp/16-12-bit/synced | 166.7 | 8/8 | 6/8 | 1.32 | 1.14 % | 0.00 % | 3.50 % | 1.07 % | 6.60 % | 0.040 | 1.91 % | 1.77 % | 1.39 % | 3 (analogue I/O cells) | 0 |
| split/clamp/12-16-bit/synced | 83.3 | 8/8 | 0/8 | 14.10 | 3.01 % | 0.00 % | 26.46 % | 2.31 % | 70.51 % | 0.022 | 2.24 % | 1.39 % | 1.39 % | 3 (analogue I/O cells) | 0 |

Thresholds (PROPOSED): functional offset NRMSE <= 5 %; biological kernel peak and tau <= 5 %, set-point <= 5 % of the set-point span, homeostatic tau <= 5 %, clamp occupancy <= 0.05, closed-loop window rate, adaptation and late rate <= 5 %. A design with a violation passes nothing. The engine sits at a clamp bound on up to 22.4 % of the steps of a held-out stimulus; its closed-loop neuron fires at 16.3 Hz on average.

Closed-loop floor (the engine against itself with eps added to the offset its neuron uses, held-out drive):

| eps | Window rate | Adaptation | Late rate |
|---|---|---|---|
| 1e-6 | 0.64 % | 0.00 % | 0.00 % |
| 1e-4 | 0.82 % | 0.00 % | 0.00 % |
| 1e-2 | 2.12 % | 0.50 % | 0.01 % |

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | other |
|---|---|---|---|---|---|---|---|---|---|---|---|
| cascade/12-bit | threshold | 66.67 | 480/500 | 15 | 30 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.5 |  |
| cascade/12-bit | rate | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 |  |
| cascade/12-bit/synced | threshold | 66.67 | 480/500 | 15 | 30 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 3 |  |
| cascade/12-bit/synced | rate | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 3 |  |
| cascade/16-bit/synced | threshold | 66.67 | 480/500 | 15 | 30 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 6 |  |
| cascade/16-bit/synced | rate | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 6 |  |
| cascade/clamp/12-bit/synced | threshold | 125.00 | 256/500 | 8 | 203 | 251 | 2 | 0.999000 / 0.999001 | 1000.0 | 1.5 |  |
| cascade/clamp/12-bit/synced | rate | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 |  |
| cascade/clamp/16-bit/synced | threshold | 166.67 | 192/500 | 6 | 102 | 168 | 1 | 0.999000 / 0.999000 | 999.0 | 1.5 |  |
| cascade/clamp/16-bit/synced | rate | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 |  |
| cascade/clamp/16-bit/synced/no-predict | threshold | 250.00 | 128/500 | 4 | 101 | 251 | 1 | 0.999000 / 0.998999 | 998.0 | 1.5 |  |
| cascade/clamp/16-bit/synced/no-predict | rate | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 |  |
| parallel/host-sum/12-bit/synced | fast | 250.00 | 128/500 | 4 | 35 | 251 | 1 | 0.999000 / 0.998999 | 998.0 | 1.5 | coefficient 0.40005 |
| parallel/host-sum/12-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | coefficient 0.10002 |
| parallel/host-sum/16-bit/synced | fast | 66.67 | 480/500 | 15 | 36 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 6 | coefficient 0.40005 |
| parallel/host-sum/16-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 6 | coefficient 0.10002 |
| parallel/clamp/12-bit/synced | fast | 66.67 | 480/500 | 15 | 36 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.2 | coefficient 0.40005 |
| parallel/clamp/12-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | coefficient 0.10002 |
| parallel/clamp/8-16-bit/synced | fast | 66.67 | 480/500 | 15 | 36 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.2 | coefficient 0.40005 |
| parallel/clamp/8-16-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | coefficient 0.10002 |
| parallel/clamp/16-bit/synced | fast | 66.67 | 480/500 | 15 | 36 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.2 | coefficient 0.40005 |
| parallel/clamp/16-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | coefficient 0.10002 |
| parallel/analogue-sum/16-bit/synced | fast | 66.67 | 480/500 | 15 | 36 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.5 | coefficient 0.40005; sum weight 0.6351 |
| parallel/analogue-sum/16-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | coefficient 0.10002; sum weight 0.4536 |
| parallel/analogue-sum/clamp/16-bit/synced | fast | 125.00 | 256/500 | 8 | 71 | 251 | 2 | 0.999000 / 0.999001 | 1000.0 | 1.2 | coefficient 0.40005; sum weight 0.6295 |
| parallel/analogue-sum/clamp/16-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.2 | coefficient 0.10002; sum weight 0.4536 |
| parallel/analogue-sum/clamp/8-16-bit/synced | fast | 166.67 | 192/500 | 6 | 35 | 168 | 1 | 0.999000 / 0.999000 | 999.0 | 1.5 | coefficient 0.40005; sum weight 0.6397 |
| parallel/analogue-sum/clamp/8-16-bit/synced | slow | 66.67 | 480/500 | 15 | 44 | 240 | 1 | 0.999714 / 0.999715 | 3502.6 | 1.5 | coefficient 0.10002; sum weight 0.4536 |
| split/12-bit | threshold | 66.67 | 480/500 | 15 | 30 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.5 |  |
| split/clamp/12-bit | threshold | 66.67 | 480/500 | 15 | 104 | 68 | 1 | 0.999000 / 0.998998 | 997.8 | 1.5 |  |
| split/clamp/12-bit/synced | threshold | 83.33 | 384/500 | 12 | 255 | 250 | 3 | 0.999000 / 0.998999 | 998.1 | 1.5 |  |
| split/clamp/16-bit/synced | threshold | 125.00 | 256/500 | 8 | 203 | 251 | 2 | 0.999000 / 0.999001 | 1000.0 | 1.5 |  |
| split/clamp/16-12-bit/synced | threshold | 166.67 | 192/500 | 6 | 102 | 168 | 1 | 0.999000 / 0.999000 | 999.0 | 1.5 |  |
| split/clamp/12-16-bit/synced | threshold | 83.33 | 384/500 | 12 | 255 | 250 | 3 | 0.999000 / 0.998999 | 998.1 | 3 |  |

## Violations

- cascade/12-bit: threshold: a clock 15x slower than the step needs host writes phase-locked to it (the host sums the deposits between ticks)
- cascade/12-bit: rate: a clock 15x slower than the step needs host writes phase-locked to it (the host sums the deposits between ticks)
- split/12-bit: threshold: a clock 15x slower than the step needs host writes phase-locked to it (the host sums the deposits between ticks)
- split/clamp/12-bit: threshold: a clock 15x slower than the step needs host writes phase-locked to it (the host sums the deposits between ticks)

## Parts

| Design | Decoded or measured | ASSUMED | Digital on the host |
|---|---|---|---|
| cascade/12-bit | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed); free-running host writes (25 us measured latency) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path) | the transition's clamp of d_thr x (and the increment when the clamp is corrected); threshold-section deposit inc s + gain (rate - target); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| cascade/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); threshold-section deposit inc s + gain (rate - target); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| cascade/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); threshold-section deposit inc s + gain (rate - target); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| cascade/clamp/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); threshold-section deposit inc s + gain (rate - target); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| cascade/clamp/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); threshold-section deposit inc s + gain (rate - target); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| cascade/clamp/16-bit/synced/no-predict | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); threshold-section deposit inc s + gain (rate - target) |
| parallel/host-sum/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); alpha fast + beta slow + gamma(k) (two multiply-adds per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| parallel/host-sum/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); alpha fast + beta slow + gamma(k) (two multiply-adds per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| parallel/clamp/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); alpha fast + beta slow + gamma(k) (two multiply-adds per step); clamp-correction state (one leaky multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| parallel/clamp/8-16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 8-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); alpha fast + beta slow + gamma(k) (two multiply-adds per step); clamp-correction state (one leaky multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| parallel/clamp/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); alpha fast + beta slow + gamma(k) (two multiply-adds per step); clamp-correction state (one leaky multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| parallel/analogue-sum/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv (analogue summing stage): not decoded; host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); + gamma(k) after the readout |
| parallel/analogue-sum/clamp/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv (analogue summing stage): not decoded; host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); + gamma(k) after the readout; clamp-correction state (one leaky multiply-add per step) |
| parallel/analogue-sum/clamp/8-16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 8-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv (analogue summing stage): not decoded; host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); + gamma(k) after the readout; clamp-correction state (one leaky multiply-add per step) |
| split/12-bit | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed); free-running host writes (25 us measured latency) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path) | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| split/clamp/12-bit | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed); free-running host writes (25 us measured latency) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path) | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| split/clamp/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| split/clamp/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| split/clamp/16-12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| split/clamp/12-16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12- and 16-bit converters are ASSUMED external parts
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound, clipped to 0-4)
- the host reads each section at the end of the step and hands the neuron clamp(d_thr x) at the next (the engine's own order: no extra latency); the cascade's threshold deposit uses the rate read one step earlier
- SumInv (analogue-sum) is in no decoded design (ASSUMED layout)
- the reference transcribes the Runner's decay, izh_transition and record phases; the closed-loop neuron transcribes neuron_kernels::integrate
