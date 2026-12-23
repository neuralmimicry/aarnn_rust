# NMDA voltage gate on the AN231E04 (SIMULATED)

Reference: the NMDA branch of `apply_synaptic_filter` at dt = 1 ms, tau 300 ms, NMDA ratio 0.25, gate 1 / (1 + exp(-0.04 (V + 40))) on each deposit. Biology (PROPOSED): Jahr-Stevens Mg2+ block, [Mg2+] 1 mM, reversal 0 mV, `I = g B(V) (E - V)` relative to its peak at -27.0 mV. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Target | Clock (Hz) | Functional | Biological | Worst ratio | NRMSE max | Charge | Shape | tau | Gate | Coincidence | vs Mg2+ block: func / bio | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | engine | 500.0 | 8/8 | 8/8 | 0.99 | 3.03 % | 2.74 % | 2.96 % | 4.95 % | 0.010 | 0.010 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| host-gate/12-bit/synced | engine | 500.0 | 3/8 | 0/8 | 11.15 | 6.20 % | 19.69 % | 5.46 % | 55.73 % | 0.058 | 0.051 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| host-gate/12-bit/free | engine | 1000.0 | 0/8 | 0/8 | 26.39 | 20.85 % | 51.42 % | 10.19 % | 131.95 % | 0.344 | 0.126 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| lut-gate/16-bit/synced | engine | 500.0 | 8/8 | 0/8 | 4.48 | 3.28 % | 2.81 % | 2.95 % | 4.71 % | 0.014 | 0.224 | 0/8 / 0/8 | 1 (the chip's one LUT) |
| lut-gate/12-bit/synced | engine | 83.3 | 0/8 | 0/8 | 20.39 | 12.78 % | 26.77 % | 9.97 % | 101.95 % | 0.090 | 0.537 | 0/8 / 0/8 | 1 (the chip's one LUT) |
| pwl-gate/16-bit/synced | engine | 333.3 | 0/8 | 0/8 | 8.88 | 6.09 % | 4.92 % | 3.37 % | 2.83 % | 0.024 | 0.444 | 0/8 / 0/8 | 2 (op-amps) |
| comparator-gate/16-bit/synced | engine | 333.3 | 0/8 | 0/8 | inf | 33.07 % | 109.22 % | 29.40 % | inf % | 0.510 | 0.788 | 0/8 / 0/8 | 2 (analogue I/O cells) |
| ungated/16-bit/synced | engine | 500.0 | 0/8 | 0/8 | 82.09 | 117.06 % | 410.44 % | 117.55 % | 1.28 % | 0.831 | 0.774 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| bio/host/16-bit/synced | biology | 500.0 | 8/8 | 8/8 | 0.58 | 2.88 % | 0.97 % | 2.90 % | 1.28 % | 0.009 | 0.008 | 8/8 / 8/8 | 3 (analogue I/O cells) |
| bio/host/12-bit/synced | biology | 500.0 | 8/8 | 5/8 | 1.25 | 3.15 % | 6.27 % | 3.15 % | 5.15 % | 0.058 | 0.022 | 8/8 / 5/8 | 3 (analogue I/O cells) |
| bio/lut/16-bit/synced | biology | 500.0 | 8/8 | 8/8 | 0.58 | 2.90 % | 0.93 % | 2.90 % | 1.21 % | 0.012 | 0.011 | 8/8 / 8/8 | 1 (the chip's one LUT) |
| bio/lut/12-bit/synced | biology | 500.0 | 5/8 | 1/8 | 25.72 | 8.17 % | 35.42 % | 7.55 % | 128.60 % | 0.049 | 0.030 | 5/8 / 1/8 | 1 (the chip's one LUT) |
| bio/lut/16-bit/synced/one-point | biology | 500.0 | 4/8 | 0/8 | 9.80 | 7.87 % | 0.93 % | 2.90 % | 1.21 % | 0.490 | 0.162 | 4/8 / 0/8 | 1 (the chip's one LUT) |

Thresholds: functional NRMSE <= 5 % (over the target's range, at least a tenth of the open-gate probe peak); biological charge, shape and tau <= 5 % for probe kernels at least a tenth of the open-gate kernel; gate and coincidence errors <= 0.05 of the open-gate charge. The worst ratio is the largest metric over its threshold across both verdicts and all instances (below 1 passes both).

## Engine against the Mg2+ block (references only, no device)

The engine's gate is centred at -40.0 mV; half the receptors are unblocked at -20.5 mV; the biological current per unit conductance peaks at -27.0 mV and reverses at 0.0 mV. Largest gate difference over -80..0 mV: 0.832 at 0.0 mV.

| V (mV) | Engine gate | B(V) | B(V)(E - V), relative |
|---|---|---|---|
| -80 | 0.168 | 0.024 | 0.180 |
| -70 | 0.231 | 0.044 | 0.288 |
| -60 | 0.310 | 0.080 | 0.441 |
| -50 | 0.401 | 0.139 | 0.640 |
| -40 | 0.500 | 0.230 | 0.850 |
| -30 | 0.599 | 0.357 | 0.990 |
| -20 | 0.690 | 0.508 | 0.939 |
| -10 | 0.769 | 0.658 | 0.607 |
| 0 | 0.832 | 0.781 | 0.000 |

Coincidence: a probe at t0 and a 50 ms depolarisation from -70 to -20 mV starting at t0 + delta. Charge over the open-gate charge; at rest the engine gives 0.231 and the biology 0.288.

| delta (ms) | Engine | Biology |
|---|---|---|
| -100 | 0.231 | 0.288 |
| -75 | 0.231 | 0.288 |
| -50 | 0.690 | 0.296 |
| -40 | 0.690 | 0.317 |
| -25 | 0.690 | 0.347 |
| -10 | 0.690 | 0.376 |
| 0 | 0.231 | 0.392 |
| 10 | 0.231 | 0.388 |
| 25 | 0.231 | 0.383 |
| 50 | 0.231 | 0.376 |
| 75 | 0.231 | 0.369 |
| 100 | 0.231 | 0.362 |

- Depolarisation 25 ms after the spike: charge x1.00 of rest in the engine, x1.33 in the biology.
- Depolarisation 25 ms before the spike: x2.98 in the engine, x1.21 in the biology.
- Asymmetry of the extra charge ((after - before) / total): engine -1.00, biology 0.41.
- Largest coincidence difference: 0.394 of the open-gate charge.
- Engine against biology on `steps-heldout`: NRMSE 28.4 %.
- Engine against biology on `ramp`: NRMSE 23.4 %.
- Engine against biology on `plateau-heldout`: NRMSE 23.9 %.
- Engine against biology on `ou-45`: NRMSE 27.2 %.

## Codes

| Design | f_clk (Hz) | SYS/CAB div | steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | gate stage | violations |
|---|---|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | host | 0 |
| host-gate/12-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | host | 0 |
| host-gate/12-bit/free | 1000.0 | 32/500 | 1 | 7 | 255 | 1 | 0.996672 / 0.996086 | 3 | host | 2 |
| lut-gate/16-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.006 | 0 |
| lut-gate/12-bit/synced | 83.3 | 384/500 | 12 | 79 | 221 | 9 | 0.996672 / 0.996670 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.006 | 0 |
| pwl-gate/16-bit/synced | 333.3 | 96/500 | 3 | 9 | 100 | 1 | 0.996672 / 0.996669 | 1.5 | PWL 0.5000 + 0.4101 x; vm -40.0 +- 48.2 mV; transfer error 0.023 | 0 |
| comparator-gate/16-bit/synced | 333.3 | 96/500 | 3 | 9 | 100 | 1 | 0.996672 / 0.996669 | 6 | comparator at x = 0.0001; vm -40.0 +- 48.2 mV; transfer error 0.500 | 0 |
| ungated/16-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | host | 0 |
| bio/host/16-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | host | 0 |
| bio/host/12-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | host | 0 |
| bio/lut/16-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.017 | 0 |
| bio/lut/12-bit/synced | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.017 | 0 |
| bio/lut/16-bit/synced/one-point | 500.0 | 64/500 | 2 | 9 | 150 | 1 | 0.996672 / 0.996670 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.017 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12- and 16-bit converters are ASSUMED external parts
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise, the measured integrator leak per section
- TransferFunction and Multiplier CAMs: 8-bit SAR on one operand, gain set by a capacitor ratio; neither is decoded on the Pi.Ka, and their accuracy beyond that is not modelled (ASSUMED)
- the gate stage runs on a fast CAB clock: its conversion delay (tens of us) is ignored (ASSUMED)
- the section is read by the host at the end of each engine step (one step of pipeline latency)
- biology: Jahr and Stevens (1990) Mg2+ block, [Mg2+] 1 mM, reversal 0 mV, conductance with the engine's NMDA decay and deposits (no rise time); PROPOSED reference
