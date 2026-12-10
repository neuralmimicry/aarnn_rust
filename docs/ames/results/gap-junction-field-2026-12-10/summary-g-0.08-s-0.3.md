# Gap junctions and volume-transmission field on the AN231E04 (SIMULATED)

Reference: `aarnn::dynamics::apply_local_gap_junction_coupling` and `volume_transmission_factors_from_positions` at dt = 1 ms, g 0.08, R 0.2, field strength 0.3, R_f 0.35; a chain of 3 coupled cells and 2 sources. Biology: ohmic reciprocal junctions and a field cleared with tau 50 ms. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances: functional against the engine, biological against the biology, never merged. All metrics are PROPOSED.

| Design | Field clock (Hz) | Functional | Biological | Worst ratio, engine (functional) | Worst ratio, biology | Gap NRMSE vs engine | Field NRMSE vs engine | Gap NRMSE vs biology | Conductance | Asymmetry | Field tau | Field area | Saturation | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| suminv/engine/16-bit | - | 8/8 | 0/8 | 0.20 | inf | 1.02 % | 0.00 % | 5.89 % | 108.69 % | 103.09 % | inf | 0.69 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| suminv/engine/12-bit | - | 8/8 | 0/8 | 0.20 | inf | 1.02 % | 0.00 % | 5.90 % | 108.70 % | 103.24 % | inf | 0.69 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| suminv/engine/10-bit | - | 8/8 | 0/8 | 0.28 | inf | 1.41 % | 0.00 % | 5.91 % | 108.72 % | 103.70 % | inf | 0.69 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| suminv/engine/10-bit/centred | - | 8/8 | 0/8 | 0.26 | inf | 1.29 % | 0.00 % | 5.96 % | 111.27 % | 104.59 % | inf | 0.69 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| suminv/bio/16-bit | - | 0/8 | 8/8 | 1.77 | 0.29 | 8.85 % | 6.60 % | 1.47 % | 0.17 % | 0.25 % | 0.00 % | 0.00 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| suminv/bio/12-bit/centred | - | 0/8 | 8/8 | 1.77 | 0.23 | 8.83 % | 6.60 % | 1.15 % | 0.45 % | 0.63 % | 0.00 % | 0.00 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| field-sections/bio/16-bit/synced | 66.7 | 0/8 | 8/8 | 1.76 | 0.05 | 8.82 % | 6.60 % | 0.00 % | 0.00 % | 0.00 % | 0.26 % | 0.23 % | 0.0083 | 1 (analogue I/O cells) | 0 |
| field-sections/bio/12-bit/synced | 83.3 | 0/8 | 8/8 | 1.76 | 0.18 | 8.82 % | 6.60 % | 0.00 % | 0.00 % | 0.00 % | 0.68 % | 0.91 % | 0.0043 | 1 (analogue I/O cells) | 0 |
| field-sections/bio/16-bit/free | 4000.0 | 0/8 | 6/8 | 1.76 | 1.96 | 8.82 % | 6.63 % | 0.00 % | 0.00 % | 0.00 % | 1.94 % | 9.80 % | 0.0000 | 1 (analogue I/O cells) | 0 |
| full/bio/16-bit/synced | 1000.0 | 0/8 | 0/8 | n/a | n/a | 8.85 % | 6.60 % | 1.49 % | 0.27 % | 0.32 % | 0.30 % | 0.33 % | 0.0001 | 0 (analogue I/O cells) | 1 |

Thresholds (PROPOSED): functional coupling-current NRMSE and field-factor NRMSE <= 5 % each against the engine; biological coupling-current NRMSE, probe conductances, reciprocity, field decay tau and field area <= 5 % each against the biology. A design with a violation passes nothing.

## The engine against the biology (digital, held-out)

The engine's kernel against the biology: coupling NRMSE 5.88 %, conductance 108.42 %, asymmetry 103.06 %, field tau inf, field area 0.69 % (biological worst ratio inf). The biology against the engine: coupling NRMSE 8.82 %, field NRMSE 6.60 % (functional worst ratio 1.76). These are the references' own departures, before any hardware.

| Matrix | Into cell | From 0 | From 1 | From 2 |
|---|---|---|---|---|
| engine (current per mV) | 0 | -0.08000 | 0.08000 | 0.00000 |
| engine (current per mV) | 1 | 0.05441 | -0.08000 | 0.02559 |
| engine (current per mV) | 2 | 0.00000 | 0.08000 | -0.08000 |
| biology (conductance) | 0 | -0.08162 | 0.08162 | 0.00000 |
| biology (conductance) | 1 | 0.08162 | -0.12000 | 0.03838 |
| biology (conductance) | 2 | 0.00000 | 0.03838 | -0.03838 |

Field decay after an isolated release, per cell (biology / engine, ms): 50.0 / none, 50.0 / none, 50.0 / none.

## Codes

| Design | Stage | f_clk (Hz) | SYS/CAB div | Steps per tick | Codes or weights (realised) | tau realised (ms) | headroom | input fs | output fs |
|---|---|---|---|---|---|---|---|---|---|
| suminv/engine/16-bit | SumInv 0 | 250000 | 1/64 | - | -0.7831, 0.7831, 0.0000 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/16-bit | SumInv 1 | 250000 | 1/64 | - | 0.5327, -0.7831, 0.2510 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/16-bit | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.7831, -0.7831 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/12-bit | SumInv 0 | 250000 | 1/64 | - | -0.7831, 0.7831, 0.0000 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/12-bit | SumInv 1 | 250000 | 1/64 | - | 0.5327, -0.7831, 0.2510 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/12-bit | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.7831, -0.7831 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/10-bit | SumInv 0 | 250000 | 1/64 | - | -0.7831, 0.7831, 0.0000 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/10-bit | SumInv 1 | 250000 | 1/64 | - | 0.5327, -0.7831, 0.2510 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/10-bit | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.7831, -0.7831 | - | 1.2 | 97.94 mV | 10.0046 |
| suminv/engine/10-bit/centred | SumInv 0 | 250000 | 1/64 | - | -0.6337, 0.6337, 0.0000 | - | 1.2 | 79.25 mV | 10.0046 |
| suminv/engine/10-bit/centred | SumInv 1 | 250000 | 1/64 | - | 0.4310, -0.6337, 0.2027 | - | 1.2 | 79.25 mV | 10.0046 |
| suminv/engine/10-bit/centred | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.6337, -0.6337 | - | 1.2 | 79.25 mV | 10.0046 |
| suminv/bio/16-bit | SumInv 0 | 250000 | 1/64 | - | -0.5556, 0.5556, 0.0000 | - | 1.2 | 97.94 mV | 14.3871 |
| suminv/bio/16-bit | SumInv 1 | 250000 | 1/64 | - | 0.5556, -0.8169, 0.2613 | - | 1.2 | 97.94 mV | 14.3871 |
| suminv/bio/16-bit | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.2613, -0.2613 | - | 1.2 | 97.94 mV | 14.3871 |
| suminv/bio/12-bit/centred | SumInv 0 | 250000 | 1/64 | - | -0.4496, 0.4496, 0.0000 | - | 1.2 | 79.25 mV | 14.3871 |
| suminv/bio/12-bit/centred | SumInv 1 | 250000 | 1/64 | - | 0.4496, -0.6610, 0.2114 | - | 1.2 | 79.25 mV | 14.3871 |
| suminv/bio/12-bit/centred | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.2114, -0.2114 | - | 1.2 | 79.25 mV | 14.3871 |
| field-sections/bio/16-bit/synced | field0 | 66.67 | 480/500 | 15 | Cin 112, Cint 143, Cout 50 | 50.4 | 1.2 | 0.10372 | 0.1794 |
| field-sections/bio/16-bit/synced | field1 | 66.67 | 480/500 | 15 | Cin 112, Cint 143, Cout 50 | 50.4 | 1.2 | 0.10372 | 0.1794 |
| field-sections/bio/16-bit/synced | field2 | 66.67 | 480/500 | 15 | Cin 112, Cint 143, Cout 50 | 50.4 | 1.2 | 0.10372 | 0.1794 |
| field-sections/bio/12-bit/synced | field0 | 83.33 | 384/500 | 12 | Cin 86, Cint 107, Cout 29 | 50.2 | 1.2 | 0.11326 | 0.1794 |
| field-sections/bio/12-bit/synced | field1 | 83.33 | 384/500 | 12 | Cin 86, Cint 107, Cout 29 | 50.2 | 1.2 | 0.11326 | 0.1794 |
| field-sections/bio/12-bit/synced | field2 | 83.33 | 384/500 | 12 | Cin 86, Cint 107, Cout 29 | 50.2 | 1.2 | 0.11326 | 0.1794 |
| field-sections/bio/16-bit/free | field0 | 4000.00 | 8/500 | 1 | Cin 12, Cint 200, Cout 1 | 50.1 | 6 | 0.20650 | 0.8971 |
| field-sections/bio/16-bit/free | field1 | 4000.00 | 8/500 | 1 | Cin 12, Cint 200, Cout 1 | 50.1 | 6 | 0.20650 | 0.8971 |
| field-sections/bio/16-bit/free | field2 | 4000.00 | 8/500 | 1 | Cin 12, Cint 200, Cout 1 | 50.1 | 6 | 0.20650 | 0.8971 |
| full/bio/16-bit/synced | SumInv 0 | 250000 | 1/64 | - | -0.4496, 0.4496, 0.0000 | - | 1.5 | 99.06 mV | 17.9838 |
| full/bio/16-bit/synced | SumInv 1 | 250000 | 1/64 | - | 0.4496, -0.6610, 0.2114 | - | 1.5 | 99.06 mV | 17.9838 |
| full/bio/16-bit/synced | SumInv 2 | 250000 | 1/64 | - | 0.0000, 0.2114, -0.2114 | - | 1.5 | 99.06 mV | 17.9838 |
| full/bio/16-bit/synced | field0 | 1000.00 | 32/500 | 1 | Cin 46, Cint 198, Cout 4 | 50.0 | 1.5 | 0.05163 | 0.2243 |
| full/bio/16-bit/synced | field1 | 1000.00 | 32/500 | 1 | Cin 46, Cint 198, Cout 4 | 50.0 | 1.5 | 0.05163 | 0.2243 |
| full/bio/16-bit/synced | field2 | 1000.00 | 32/500 | 1 | Cin 46, Cint 198, Cout 4 | 50.0 | 1.5 | 0.05163 | 0.2243 |

## Violations

- full/bio/16-bit/synced: a cluster needs 12 analogue I/O cells and 6 op-amps; the chip has 7 and 8

## Parts

| Design | Op-amps | I/O cells | Decoded or measured | Unseen | ASSUMED | Digital on the host |
|---|---|---|---|---|---|---|
| suminv/engine/16-bit | 3 | 6 | - | SumInv (summing stage) layout: in no decoded public design | 16-bit external input DAC per analogue input; 16-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch) | the engine's field: Gaussian source sums, tone and clamp |
| suminv/engine/12-bit | 3 | 6 | - | SumInv (summing stage) layout: in no decoded public design | 12-bit external input DAC per analogue input; 12-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch) | the engine's field: Gaussian source sums, tone and clamp |
| suminv/engine/10-bit | 3 | 6 | - | SumInv (summing stage) layout: in no decoded public design | 10-bit external input DAC per analogue input; 10-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch) | the engine's field: Gaussian source sums, tone and clamp |
| suminv/engine/10-bit/centred | 3 | 6 | - | SumInv (summing stage) layout: in no decoded public design | 10-bit external input DAC per analogue input; 10-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch) | the cluster mean, subtracted before the DACs (3 adds); the engine's field: Gaussian source sums, tone and clamp |
| suminv/bio/16-bit | 3 | 6 | - | SumInv (summing stage) layout: in no decoded public design | 16-bit external input DAC per analogue input; 16-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch) | the biological field: Gaussian source sums and the clearance (one multiply-add per cell), tone and clamp |
| suminv/bio/12-bit/centred | 3 | 6 | - | SumInv (summing stage) layout: in no decoded public design | 12-bit external input DAC per analogue input; 12-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch) | the cluster mean, subtracted before the DACs (3 adds); the biological field: Gaussian source sums and the clearance (one multiply-add per cell), tone and clamp |
| field-sections/bio/16-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | - | 16-bit external input DAC per analogue input; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the biological coupling currents: 9 multiply-adds per step; field deposits (1 - d) sum_src G(d) per cell; factor clamp(1 + s tone/3 c); bilinear completion and between-tick prediction of each section |
| field-sections/bio/12-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | - | 12-bit external input DAC per analogue input; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the biological coupling currents: 9 multiply-adds per step; field deposits (1 - d) sum_src G(d) per cell; factor clamp(1 + s tone/3 c); bilinear completion and between-tick prediction of each section |
| field-sections/bio/16-bit/free | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz); free-running host writes (25 us measured latency) | - | 16-bit external input DAC per analogue input; 16-bit external ADC per readout (the Pi.Ka has no ADC path) | the biological coupling currents: 9 multiply-adds per step; field deposits (1 - d) sum_src G(d) per cell; factor clamp(1 + s tone/3 c); bilinear completion and between-tick prediction of each section |
| full/bio/16-bit/synced | 6 | 12 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | SumInv (summing stage) layout: in no decoded public design | 16-bit external input DAC per analogue input; 16-bit external ADC per readout (the Pi.Ka has no ADC path); SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch); host writes phase-locked to the CAB clocks | the cluster mean, subtracted before the DACs (3 adds); field deposits (1 - d) sum_src G(d) per cell; factor clamp(1 + s tone/3 c); bilinear completion and between-tick prediction of each section |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- converters (8-16 bit) are ASSUMED external parts; the SumInv layout is unseen in any decoded design and is modelled as capacitor-ratio weights with 0.1 % mismatch, an auto-nulled offset through the noise gain and switched-capacitor noise
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound)
- the cluster is three inhibitory (fast-spiking) cells in a chain, all coupled (the human profile couples inhibitory cells only); the field's two sources are neuromodulatory cells active at the steps the stimulus marks
- the reference is the engine's own functions (apply_local_gap_junction_coupling with the mean-field fallback, volume_transmission_factors_from_positions); the gap current is scored before the field factor multiplies the cell's current
- biology: ohmic, non-rectifying, reciprocal junctions (Cx36-like) with conductances g w_ij over the cluster's mean summed weight; the field from one release spreads over a first-order clearance kernel of unit area (the engine's one-step field is taken as one release's total exposure), with the engine's spatial profile, tone and clamp
