# Adaptive threshold and rate homeostasis on the AN231E04 (SIMULATED)

Reference: the Runner's decay, `izh_transition` and record phases at dt = 1 ms, threshold tau 200 ms, increment 0.5, clamp [-2, 5], homeostasis tau 2000 ms, gain 0.25, target 3 Hz; closed loop with the Izhikevich neuron (a 0.02, b 0.2, c -65, d 8). Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Clocks (Hz) | Functional | Biological | Worst ratio | Offset NRMSE max | Kernel peak | Kernel tau | Set-point | Homeo tau | Clamp occ. | CL rate | CL adapt | CL late rate | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| cascade/12-bit | 1000.0 / 66.7 | 0/8 | 0/8 | n/a | 14.60 % | 10.80 % | 44.77 % | 2.77 % | 33.92 % | 0.217 | 3.04 % | 8.55 % | 2.78 % | 1 (analogue I/O cells) | 2 |
| cascade/12-bit/synced | 83.3 / 83.3 | 0/8 | 0/8 | 60.52 | 13.04 % | 0.06 % | 4.85 % | 5.35 % | 302.62 % | 0.204 | 3.20 % | 2.81 % | 2.81 % | 1 (analogue I/O cells) | 0 |
| cascade/16-bit/synced | 1000.0 / 83.3 | 0/8 | 0/8 | 4.46 | 15.30 % | 0.39 % | 0.99 % | 2.56 % | 3.57 % | 0.223 | 2.80 % | 2.76 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| cascade/clamp/12-bit/synced | 83.3 / 125.0 | 8/8 | 0/8 | 55.41 | 4.22 % | 0.06 % | 4.60 % | 2.25 % | 277.04 % | 0.002 | 2.95 % | 2.81 % | 2.81 % | 1 (analogue I/O cells) | 0 |
| cascade/clamp/16-bit/synced | 1000.0 / 125.0 | 8/8 | 8/8 | 0.55 | 1.22 % | 0.38 % | 0.35 % | 0.41 % | 2.58 % | 0.002 | 2.51 % | 2.76 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| cascade/clamp/16-bit/synced/no-predict | 1000.0 / 125.0 | 8/8 | 7/8 | 1.46 | 1.40 % | 0.42 % | 0.73 % | 0.41 % | 3.25 % | 0.002 | 2.74 % | 7.32 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| parallel/host-sum/12-bit/synced | 1000.0 / 125.0 | 0/8 | 0/8 | 3.97 | 12.20 % | 0.91 % | 1.23 % | 2.36 % | 2.08 % | 0.198 | 2.94 % | 2.76 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| parallel/host-sum/16-bit/synced | 1000.0 / 125.0 | 0/8 | 0/8 | 3.97 | 12.21 % | 0.64 % | 0.29 % | 2.41 % | 1.45 % | 0.198 | 2.98 % | 8.49 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| parallel/clamp/12-bit/synced | 500.0 / 66.7 | 8/8 | 8/8 | 0.65 | 1.75 % | 1.93 % | 2.76 % | 1.36 % | 3.26 % | 0.002 | 3.05 % | 2.76 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| parallel/clamp/8-16-bit/synced | 166.7 / 125.0 | 8/8 | 8/8 | 0.61 | 2.91 % | 0.27 % | 3.06 % | 1.23 % | 1.83 % | 0.003 | 2.90 % | 2.76 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| parallel/clamp/16-bit/synced | 500.0 / 125.0 | 8/8 | 8/8 | 0.57 | 1.65 % | 2.42 % | 0.62 % | 0.77 % | 1.69 % | 0.002 | 2.85 % | 2.76 % | 2.76 % | 1 (analogue I/O cells) | 0 |
| parallel/analogue-sum/16-bit/synced | 500.0 / 125.0 | 0/8 | 0/8 | 4.49 | 15.51 % | 4.52 % | 1.09 % | 2.82 % | 1.64 % | 0.225 | 3.04 % | 2.76 % | 2.76 % | 2 (op-amps) | 0 |
| parallel/analogue-sum/clamp/16-bit/synced | 250.0 / 125.0 | 8/8 | 8/8 | 0.91 | 4.56 % | 3.63 % | 0.53 % | 0.66 % | 1.64 % | 0.014 | 2.80 % | 2.76 % | 2.76 % | 2 (op-amps) | 0 |
| parallel/analogue-sum/clamp/8-16-bit/synced | 500.0 / 125.0 | 8/8 | 8/8 | 0.75 | 2.80 % | 3.74 % | 1.34 % | 1.89 % | 1.48 % | 0.008 | 2.86 % | 2.78 % | 2.78 % | 2 (op-amps) | 0 |
| split/12-bit | 1000.0 | 0/8 | 0/8 | n/a | 14.53 % | 10.80 % | 34.79 % | 3.09 % | 37.28 % | 0.217 | 2.87 % | 8.55 % | 2.76 % | 3 (analogue I/O cells) | 1 |
| split/clamp/12-bit | 1000.0 | 0/8 | 0/8 | n/a | 8.84 % | 10.29 % | 35.78 % | 1.69 % | 35.40 % | 0.002 | 2.41 % | 7.32 % | 2.76 % | 3 (analogue I/O cells) | 1 |
| split/clamp/12-bit/synced | 66.7 | 8/8 | 0/8 | 55.44 | 4.63 % | 0.03 % | 3.14 % | 2.68 % | 277.20 % | 0.002 | 3.09 % | 2.80 % | 2.80 % | 3 (analogue I/O cells) | 0 |
| split/clamp/16-bit/synced | 1000.0 | 8/8 | 8/8 | 0.57 | 1.24 % | 0.34 % | 0.88 % | 0.30 % | 2.06 % | 0.002 | 2.85 % | 2.76 % | 2.76 % | 3 (analogue I/O cells) | 0 |
| split/clamp/16-12-bit/synced | 1000.0 | 8/8 | 7/8 | 1.47 | 1.25 % | 0.36 % | 0.91 % | 0.32 % | 1.91 % | 0.002 | 2.94 % | 7.34 % | 2.76 % | 3 (analogue I/O cells) | 0 |
| split/clamp/12-16-bit/synced | 83.3 | 8/8 | 0/8 | 54.70 | 4.17 % | 0.03 % | 3.81 % | 2.14 % | 273.50 % | 0.002 | 2.91 % | 2.81 % | 2.81 % | 3 (analogue I/O cells) | 0 |

Thresholds (PROPOSED): functional offset NRMSE <= 5 %; biological kernel peak and tau <= 5 %, set-point <= 5 % of the set-point span, homeostatic tau <= 5 %, clamp occupancy <= 0.05, closed-loop window rate, adaptation and late rate <= 5 %. A design with a violation passes nothing. The engine sits at a clamp bound on up to 1.9 % of the steps of a held-out stimulus; its closed-loop neuron fires at 19.6 Hz on average.

Closed-loop floor (the engine against itself with eps added to the offset its neuron uses, held-out drive):

| eps | Window rate | Adaptation | Late rate |
|---|---|---|---|
| 1e-6 | 0.68 % | 0.08 % | 0.08 % |
| 1e-4 | 0.12 % | 0.00 % | 0.00 % |
| 1e-2 | 2.27 % | 2.76 % | 2.76 % |

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | other |
|---|---|---|---|---|---|---|---|---|---|---|---|
| cascade/12-bit | threshold | 1000.00 | 32/500 | 1 | 11 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.5 |  |
| cascade/12-bit | rate | 66.67 | 480/500 | 15 | 39 | 137 | 1 | 0.999500 / 0.999501 | 2002.6 | 1.5 |  |
| cascade/12-bit/synced | threshold | 83.33 | 384/500 | 12 | 176 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 |  |
| cascade/12-bit/synced | rate | 83.33 | 384/500 | 12 | 39 | 170 | 1 | 0.999500 / 0.999500 | 1998.2 | 1.2 |  |
| cascade/16-bit/synced | threshold | 1000.00 | 32/500 | 1 | 11 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 3 |  |
| cascade/16-bit/synced | rate | 83.33 | 384/500 | 12 | 39 | 170 | 1 | 0.999500 / 0.999500 | 1998.2 | 3 |  |
| cascade/clamp/12-bit/synced | threshold | 83.33 | 384/500 | 12 | 255 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 |  |
| cascade/clamp/12-bit/synced | rate | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.2 |  |
| cascade/clamp/16-bit/synced | threshold | 1000.00 | 32/500 | 1 | 20 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.5 |  |
| cascade/clamp/16-bit/synced | rate | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.5 |  |
| cascade/clamp/16-bit/synced/no-predict | threshold | 1000.00 | 32/500 | 1 | 20 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 6 |  |
| cascade/clamp/16-bit/synced/no-predict | rate | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 6 |  |
| parallel/host-sum/12-bit/synced | fast | 1000.00 | 32/500 | 1 | 12 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.2 | coefficient 0.47229 |
| parallel/host-sum/12-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.2 | coefficient 0.02783 |
| parallel/host-sum/16-bit/synced | fast | 1000.00 | 32/500 | 1 | 12 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.2 | coefficient 0.47229 |
| parallel/host-sum/16-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.2 | coefficient 0.02783 |
| parallel/clamp/12-bit/synced | fast | 500.00 | 64/500 | 2 | 12 | 100 | 1 | 0.995012 / 0.995017 | 200.2 | 1.5 | coefficient 0.47229 |
| parallel/clamp/12-bit/synced | slow | 66.67 | 480/500 | 15 | 39 | 137 | 1 | 0.999500 / 0.999501 | 2002.6 | 1.5 | coefficient 0.02783 |
| parallel/clamp/8-16-bit/synced | fast | 166.67 | 192/500 | 6 | 36 | 99 | 3 | 0.995012 / 0.995017 | 200.2 | 1.5 | coefficient 0.47229 |
| parallel/clamp/8-16-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.5 | coefficient 0.02783 |
| parallel/clamp/16-bit/synced | fast | 500.00 | 64/500 | 2 | 12 | 100 | 1 | 0.995012 / 0.995017 | 200.2 | 1.5 | coefficient 0.47229 |
| parallel/clamp/16-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.5 | coefficient 0.02783 |
| parallel/analogue-sum/16-bit/synced | fast | 500.00 | 64/500 | 2 | 12 | 100 | 1 | 0.995012 / 0.995017 | 200.2 | 3 | coefficient 0.47229; sum weight 0.8795 |
| parallel/analogue-sum/16-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 3 | coefficient 0.02783; sum weight 0.1604 |
| parallel/analogue-sum/clamp/16-bit/synced | fast | 250.00 | 128/500 | 4 | 60 | 248 | 5 | 0.995012 / 0.995014 | 200.1 | 1.2 | coefficient 0.47229; sum weight 0.8812 |
| parallel/analogue-sum/clamp/16-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.2 | coefficient 0.02783; sum weight 0.1604 |
| parallel/analogue-sum/clamp/8-16-bit/synced | fast | 500.00 | 64/500 | 2 | 12 | 100 | 1 | 0.995012 / 0.995017 | 200.2 | 1.5 | coefficient 0.47229; sum weight 0.8795 |
| parallel/analogue-sum/clamp/8-16-bit/synced | slow | 125.00 | 256/500 | 8 | 39 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 1.5 | coefficient 0.02783; sum weight 0.1604 |
| split/12-bit | threshold | 1000.00 | 32/500 | 1 | 11 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.5 |  |
| split/clamp/12-bit | threshold | 1000.00 | 32/500 | 1 | 20 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.5 |  |
| split/clamp/12-bit/synced | threshold | 66.67 | 480/500 | 15 | 255 | 193 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 |  |
| split/clamp/16-bit/synced | threshold | 1000.00 | 32/500 | 1 | 20 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 3 |  |
| split/clamp/16-12-bit/synced | threshold | 1000.00 | 32/500 | 1 | 20 | 200 | 1 | 0.995012 / 0.995015 | 200.1 | 1.2 |  |
| split/clamp/12-16-bit/synced | threshold | 83.33 | 384/500 | 12 | 255 | 243 | 15 | 0.995012 / 0.995013 | 200.1 | 1.2 |  |

## Violations

- cascade/12-bit: threshold: CAB clock period 1.000 ms is not shorter than the 0.880 ms a host input is surely held: an input can fall between ticks
- cascade/12-bit: rate: a clock 15x slower than the step needs host writes phase-locked to it (the host sums the deposits between ticks)
- split/12-bit: threshold: CAB clock period 1.000 ms is not shorter than the 0.880 ms a host input is surely held: an input can fall between ticks
- split/clamp/12-bit: threshold: CAB clock period 1.000 ms is not shorter than the 0.880 ms a host input is surely held: an input can fall between ticks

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
| split/12-bit | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed); free-running host writes (25 us measured latency) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path) | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step) |
| split/clamp/12-bit | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed); free-running host writes (25 us measured latency) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path) | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step) |
| split/clamp/12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |
| split/clamp/16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step) |
| split/clamp/16-12-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 16-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step) |
| split/clamp/12-16-bit/synced | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed) | 12-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the transition's clamp of d_thr x (and the increment when the clamp is corrected); rate EMA (one multiply-add per step); between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step) |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12- and 16-bit converters are ASSUMED external parts
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound, clipped to 0-4)
- the host reads each section at the end of the step and hands the neuron clamp(d_thr x) at the next (the engine's own order: no extra latency); the cascade's threshold deposit uses the rate read one step earlier
- SumInv (analogue-sum) is in no decoded design (ASSUMED layout)
- the reference transcribes the Runner's decay, izh_transition and record phases; the closed-loop neuron transcribes neuron_kernels::integrate
