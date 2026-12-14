# Triplet metaplasticity, scaling and Dale's principle on the AN231E04 (SIMULATED)

Reference: `triplet_eta_scale`, `weight_delta` (STDP), `apply_weight_delta` and `slow_maintenance_rows` every 5 ms at dt = 1 ms; traces 20 ms, rate EMA 2000 ms, eta 0.002, A_ltp 0.25, A_ltd 0.15, scaling 0.002 toward 1, Dale strictness 0.75. Biology: the minimal triplet rule (Pfister & Gerstner 2006, visual cortex), scaling over hours, strict Dale. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances: functional against the engine, biological against the biology, never merged. All metrics are PROPOSED.

| Design | Clocks (Hz) | Functional | Biological | Worst ratio, engine (functional) | Worst ratio, biology | Weight NRMSE vs engine | Weight NRMSE vs biology | Frequency | Window | Rate | Scaling | Dale | Saturation | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| traces/engine/16-bit/synced | 83.3 | 8/8 | 0/8 | 0.10 | 584.79 | 0.48 % | 2923.95 % | 93.45 % | 55.94 % | 101.63 % | 37.41 % | 0 | 0.0000 | 1 (analogue I/O cells) | 0 |
| traces/engine/12-bit/synced | 66.7 | 8/8 | 0/8 | 0.14 | 584.79 | 0.72 % | 2923.95 % | 93.46 % | 55.94 % | 101.65 % | 37.41 % | 0 | 0.0001 | 1 (analogue I/O cells) | 0 |
| traces/engine/16-bit/free | 8000.0 | 7/8 | 0/8 | 1.10 | 584.79 | 5.51 % | 2923.95 % | 97.25 % | 56.31 % | 101.88 % | 37.41 % | 0 | 0.0000 | 1 (analogue I/O cells) | 0 |
| rates/engine/16-bit/synced | 125.0 | 8/8 | 0/8 | 0.00 | 584.79 | 0.00 % | 2923.95 % | 93.29 % | 55.91 % | 101.58 % | 37.41 % | 0 | 0.0000 | 1 (analogue I/O cells) | 0 |
| traces+rates/engine/16-bit/synced | 1000.0, 66.7 | 0/8 | 0/8 | n/a | n/a | 0.84 % | 2923.95 % | 93.53 % | 56.01 % | 101.67 % | 37.41 % | 0 | 0.0000 | 0 (analogue I/O cells) | 1 |
| triplet/bio/16-bit/synced | 250.0 | 0/8 | 8/8 | 76.51 | 0.25 | 382.53 % | 0.59 % | 1.27 % | 0.21 % | 1.04 % | 0.00 % | 0 | 0.0000 | 1 (analogue I/O cells) | 0 |
| triplet/bio/12-bit/synced | 66.7 | 0/8 | 8/8 | 76.94 | 0.18 | 384.69 % | 0.52 % | 0.89 % | 0.26 % | 0.79 % | 0.00 % | 0 | 0.0001 | 1 (analogue I/O cells) | 0 |

Thresholds (PROPOSED): functional weight NRMSE <= 5 % against the engine (floored at 1 % of w_max) and no Dale violation; biological weight NRMSE, frequency curve, window, rate curve and scaling <= 5 % each against the biology, and no Dale violation. A design with a violation passes nothing.

## The engine against the biology (digital, held-out)

The engine's kernel against the biology: weight NRMSE 2923.95 %, frequency 93.29 %, window 55.91 %, rate 101.58 %, scaling 37.41 % (biological worst ratio 584.79). The biology against the engine: weight NRMSE 381.02 % (functional worst ratio 76.20). These are the references' own departures, before any hardware.

| Pairing (Hz) | dt (ms) | Excitatory weight change, biology | engine |
|---|---|---|---|
| 1 | +10 | +0.00000 | +0.01027 |
| 1 | -10 | -0.02230 | -0.01029 |
| 10 | +10 | +0.00754 | +0.01235 |
| 10 | -10 | -0.02334 | -0.01242 |
| 20 | +10 | +0.01273 | +0.01230 |
| 20 | -10 | -0.02433 | -0.01238 |
| 40 | +10 | +0.02166 | +0.00649 |
| 40 | -10 | -0.00033 | -0.00648 |
| 50 | +10 | +0.02724 | +0.00183 |
| 50 | -10 | +0.02342 | -0.00180 |

| Window dt (ms, 2 Hz) | biology | engine |
|---|---|---|
| -50 | -0.00454 | -0.00096 |
| -25 | -0.00952 | -0.00339 |
| -10 | -0.01486 | -0.00742 |
| -5 | -0.01724 | -0.00977 |
| +5 | +0.00015 | +0.00979 |
| +10 | +0.00011 | +0.00739 |
| +25 | +0.00005 | +0.00338 |
| +50 | +0.00001 | +0.00095 |

| Post rate (Hz, pre 10 Hz, 10 s) | biology | engine |
|---|---|---|
| 2 | -0.01227 | +0.00048 |
| 10 | -0.03399 | -0.00095 |
| 20 | +0.00343 | -0.00772 |
| 40 | +0.29348 | -0.00464 |

Scaling probe (3 s of silence, summed strength 1.6 against the target 1.0): relative change biology +0.0000, engine -0.3741.

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | input fs | state fs |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| traces/engine/16-bit/synced | x_a | 83.33 | 384/500 | 12 | 255 | 191 | 157 | 0.951229 / 0.951230 | 20.6 | 1.5 | 2.9268 | 3.9946 |
| traces/engine/16-bit/synced | x_b | 83.33 | 384/500 | 12 | 255 | 191 | 157 | 0.951229 / 0.951230 | 20.6 | 1.5 | 2.9268 | 3.9946 |
| traces/engine/16-bit/synced | x_p | 83.33 | 384/500 | 12 | 255 | 191 | 157 | 0.951229 / 0.951230 | 20.6 | 1.5 | 4.7359 | 6.4635 |
| traces/engine/12-bit/synced | x_a | 66.67 | 480/500 | 15 | 233 | 137 | 153 | 0.951229 / 0.951229 | 20.9 | 1.2 | 2.1240 | 2.6473 |
| traces/engine/12-bit/synced | x_b | 66.67 | 480/500 | 15 | 177 | 137 | 153 | 0.951229 / 0.951229 | 20.9 | 1.2 | 1.8785 | 3.0848 |
| traces/engine/12-bit/synced | x_p | 66.67 | 480/500 | 15 | 240 | 137 | 153 | 0.951229 / 0.951229 | 20.9 | 1.2 | 3.2610 | 3.9423 |
| traces/engine/16-bit/free | x_a | 8000.00 | 4/500 | 1 | 9 | 160 | 1 | 0.951229 / 0.951366 | 20.1 | 1.2 | 1.2000 | 2.6473 |
| traces/engine/16-bit/free | x_b | 8000.00 | 4/500 | 1 | 8 | 160 | 1 | 0.951229 / 0.951366 | 20.1 | 1.2 | 1.2000 | 3.0848 |
| traces/engine/16-bit/free | x_p | 8000.00 | 4/500 | 1 | 6 | 160 | 1 | 0.951229 / 0.951366 | 20.1 | 1.2 | 1.2000 | 3.9423 |
| rates/engine/16-bit/synced | rate_a | 125.00 | 256/500 | 8 | 24 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 3 | 0.0030 | 0.0321 |
| rates/engine/16-bit/synced | rate_b | 125.00 | 256/500 | 8 | 22 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 3 | 0.0030 | 0.0348 |
| rates/engine/16-bit/synced | rate_p | 125.00 | 256/500 | 8 | 12 | 253 | 1 | 0.999500 / 0.999499 | 1996.1 | 3 | 0.0045 | 0.0952 |
| traces+rates/engine/16-bit/synced | x_a | 1000.00 | 32/500 | 1 | 112 | 234 | 12 | 0.951229 / 0.951212 | 20.0 | 1.5 | 1.5000 | 3.3091 |
| traces+rates/engine/16-bit/synced | x_b | 1000.00 | 32/500 | 1 | 96 | 234 | 12 | 0.951229 / 0.951212 | 20.0 | 1.5 | 1.5000 | 3.8560 |
| traces+rates/engine/16-bit/synced | x_p | 1000.00 | 32/500 | 1 | 75 | 234 | 12 | 0.951229 / 0.951212 | 20.0 | 1.5 | 1.5000 | 4.9278 |
| traces+rates/engine/16-bit/synced | rate_a | 66.67 | 480/500 | 15 | 13 | 137 | 1 | 0.999500 / 0.999501 | 2002.6 | 1.5 | 0.0015 | 0.0161 |
| traces+rates/engine/16-bit/synced | rate_b | 66.67 | 480/500 | 15 | 12 | 137 | 1 | 0.999500 / 0.999501 | 2002.6 | 1.5 | 0.0015 | 0.0174 |
| traces+rates/engine/16-bit/synced | rate_p | 66.67 | 480/500 | 15 | 9 | 137 | 1 | 0.999500 / 0.999501 | 2002.6 | 1.5 | 0.0030 | 0.0476 |
| triplet/bio/16-bit/synced | r1_a | 250.00 | 128/500 | 4 | 255 | 253 | 68 | 0.942213 / 0.942218 | 16.9 | 6 | 11.6533 | 14.6698 |
| triplet/bio/16-bit/synced | o1_p | 250.00 | 128/500 | 4 | 141 | 254 | 32 | 0.970762 / 0.970764 | 33.7 | 6 | 11.8246 | 23.9312 |
| triplet/bio/16-bit/synced | o2_p | 250.00 | 128/500 | 4 | 70 | 252 | 9 | 0.991266 / 0.991258 | 113.9 | 6 | 11.9476 | 44.6770 |
| triplet/bio/12-bit/synced | r1_a | 66.67 | 480/500 | 15 | 255 | 129 | 186 | 0.942213 / 0.942213 | 17.9 | 1.2 | 2.0764 | 2.5652 |
| triplet/bio/12-bit/synced | o1_p | 66.67 | 480/500 | 15 | 255 | 223 | 125 | 0.970762 / 0.970762 | 34.3 | 1.2 | 3.8035 | 5.1911 |
| triplet/bio/12-bit/synced | o2_p | 66.67 | 480/500 | 15 | 138 | 242 | 34 | 0.991266 / 0.991267 | 114.2 | 1.2 | 4.4765 | 8.9354 |

## Violations

- traces+rates/engine/16-bit/synced: 6 sections need 12 analogue I/O cells; the chip has 7

## Parts

| Design | Op-amps | I/O cells | Decoded or measured | ASSUMED | Digital on the host |
|---|---|---|---|---|---|
| traces/engine/16-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the traces not on the chip (one multiply-add per step each); on the chip: x_a, x_b, x_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); the network gain clamp(1 + A_ltp <x>^2 - A_ltd <rate>), a reduction over every cell; pair STDP updates at spikes and the weight bounds; every 5 ms the row-sum scaling and the Dale blend (slow_maintenance_rows); bilinear completion and between-tick prediction of each section |
| traces/engine/12-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the traces not on the chip (one multiply-add per step each); on the chip: x_a, x_b, x_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); the network gain clamp(1 + A_ltp <x>^2 - A_ltd <rate>), a reduction over every cell; pair STDP updates at spikes and the weight bounds; every 5 ms the row-sum scaling and the Dale blend (slow_maintenance_rows); bilinear completion and between-tick prediction of each section |
| traces/engine/16-bit/free | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz); free-running host writes (25 us measured latency) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path) | the traces not on the chip (one multiply-add per step each); on the chip: x_a, x_b, x_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); the network gain clamp(1 + A_ltp <x>^2 - A_ltd <rate>), a reduction over every cell; pair STDP updates at spikes and the weight bounds; every 5 ms the row-sum scaling and the Dale blend (slow_maintenance_rows); bilinear completion and between-tick prediction of each section |
| rates/engine/16-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the traces not on the chip (one multiply-add per step each); on the chip: rate_a, rate_b, rate_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); the network gain clamp(1 + A_ltp <x>^2 - A_ltd <rate>), a reduction over every cell; pair STDP updates at spikes and the weight bounds; every 5 ms the row-sum scaling and the Dale blend (slow_maintenance_rows); bilinear completion and between-tick prediction of each section |
| traces+rates/engine/16-bit/synced | 6 | 12 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the traces not on the chip (one multiply-add per step each); on the chip: x_a, x_b, x_p, rate_a, rate_b, rate_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); the network gain clamp(1 + A_ltp <x>^2 - A_ltd <rate>), a reduction over every cell; pair STDP updates at spikes and the weight bounds; every 5 ms the row-sum scaling and the Dale blend (slow_maintenance_rows); bilinear completion and between-tick prediction of each section |
| triplet/bio/16-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | 16-bit external input DAC per section; 16-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the traces not on the chip (one multiply-add per step each); on the chip: r1_a, o1_p, o2_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); triplet updates at spikes (A3+ r1 o2 at a postsynaptic spike, A2- o1 at a presynaptic one) and the bounds; bilinear completion and between-tick prediction of each section |
| triplet/bio/12-bit/synced | 3 | 6 | FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz) | 12-bit external input DAC per section; 12-bit external ADC per readout (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clocks | the traces not on the chip (one multiply-add per step each); on the chip: r1_a, o1_p, o2_p; the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor); triplet updates at spikes (A3+ r1 o2 at a postsynaptic spike, A2- o1 at a presynaptic one) and the bounds; bilinear completion and between-tick prediction of each section |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12- and 16-bit converters are ASSUMED external parts
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound)
- the site is three cells (excitatory a, inhibitory b, postsynaptic p); the network means of the gain run over these three cells, the rate homeostat is on, neuromodulation gates eta at 1, the homeostat's per-row budget is 1
- the reference is the engine's own functions (triplet_eta_scale, weight_delta, apply_weight_delta, slow_maintenance_rows every 5 ms) in the Runner's order: traces decay, spikes add, learning, maintenance
- biology: the minimal all-to-all triplet rule of Pfister & Gerstner (2006, visual cortex: tau+ 16.8 ms, tau- 33.7 ms, tau_y 114 ms, A3+ 6.5e-3, A2- 7.1e-3), scaled so that A2- equals the engine's eta; synaptic scaling acts over hours (Turrigiano et al. 1998), so not within the protocols; Dale's principle strict; the inhibitory synapse keeps the engine's pair rule
