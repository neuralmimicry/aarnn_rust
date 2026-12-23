# NMDA voltage gate on the AN231E04 (SIMULATED)

Reference: the NMDA branch of `apply_synaptic_filter` at dt = 1 ms, tau 100 ms, NMDA ratio 0.25, gate 1 / (1 + exp(-0.15 (V + 40))) on each deposit. Biology (PROPOSED): Jahr-Stevens Mg2+ block, [Mg2+] 1 mM, reversal 0 mV, `I = g B(V) (E - V)` relative to its peak at -27.0 mV. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Target | Clock (Hz) | Functional | Biological | Worst ratio | NRMSE max | Charge | Shape | tau | Gate | Coincidence | vs Mg2+ block: func / bio | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | engine | 2000.0 | 8/8 | 8/8 | 0.36 | 1.81 % | 1.09 % | 1.06 % | 1.22 % | 0.009 | 0.011 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| host-gate/12-bit/synced | engine | 1000.0 | 5/8 | 6/8 | 1.42 | 7.12 % | 6.11 % | 2.43 % | 3.70 % | 0.018 | 0.027 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| host-gate/12-bit/free | engine | 2000.0 | 3/8 | 4/8 | 5.25 | 10.20 % | 11.88 % | 3.77 % | 7.24 % | 0.018 | 0.262 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| lut-gate/16-bit/synced | engine | 2000.0 | 8/8 | 8/8 | 0.50 | 1.73 % | 2.49 % | 1.21 % | 1.23 % | 0.011 | 0.013 | 0/8 / 0/8 | 1 (the chip's one LUT) |
| lut-gate/12-bit/synced | engine | 500.0 | 0/8 | 0/8 | 6.70 | 5.55 % | 6.70 % | 5.12 % | 4.13 % | 0.030 | 0.335 | 0/8 / 0/8 | 1 (the chip's one LUT) |
| pwl-gate/16-bit/synced | engine | 125.0 | 0/8 | 0/8 | 13.99 | 10.85 % | 19.53 % | 11.00 % | 0.38 % | 0.083 | 0.699 | 0/8 / 0/8 | 2 (op-amps) |
| comparator-gate/16-bit/synced | engine | 83.3 | 0/8 | 0/8 | inf | 28.71 % | 100.05 % | 28.94 % | inf % | 0.556 | 1.048 | 0/8 / 0/8 | 2 (analogue I/O cells) |
| ungated/16-bit/synced | engine | 1000.0 | 0/8 | 0/8 | 57.14 | 285.70 % | 211.76 % | 61.18 % | 0.45 % | 0.991 | 0.991 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| bio/host/16-bit/synced | biology | 2000.0 | 8/8 | 8/8 | 0.21 | 1.03 % | 0.62 % | 1.03 % | 0.68 % | 0.008 | 0.004 | 8/8 / 8/8 | 3 (analogue I/O cells) |
| bio/host/12-bit/synced | biology | 2000.0 | 8/8 | 8/8 | 0.53 | 1.24 % | 2.22 % | 1.13 % | 1.85 % | 0.026 | 0.009 | 8/8 / 8/8 | 3 (analogue I/O cells) |
| bio/lut/16-bit/synced | biology | 2000.0 | 8/8 | 8/8 | 0.26 | 1.04 % | 0.79 % | 1.04 % | 0.65 % | 0.013 | 0.008 | 8/8 / 8/8 | 1 (the chip's one LUT) |
| bio/lut/12-bit/synced | biology | 2000.0 | 8/8 | 1/8 | 2.65 | 2.79 % | 12.95 % | 2.77 % | 13.24 % | 0.027 | 0.024 | 8/8 / 1/8 | 1 (the chip's one LUT) |
| bio/lut/16-bit/synced/one-point | biology | 2000.0 | 8/8 | 2/8 | 3.14 | 2.68 % | 0.79 % | 1.04 % | 0.65 % | 0.157 | 0.057 | 8/8 / 2/8 | 1 (the chip's one LUT) |

Thresholds: functional NRMSE <= 5 % (over the target's range, at least a tenth of the open-gate probe peak); biological charge, shape and tau <= 5 % for probe kernels at least a tenth of the open-gate kernel; gate and coincidence errors <= 0.05 of the open-gate charge. The worst ratio is the largest metric over its threshold across both verdicts and all instances (below 1 passes both).

## Engine against the Mg2+ block (references only, no device)

The engine's gate is centred at -40.0 mV; half the receptors are unblocked at -20.5 mV; the biological current per unit conductance peaks at -27.0 mV and reverses at 0.0 mV. Largest gate difference over -80..0 mV: 0.998 at 0.0 mV.

| V (mV) | Engine gate | B(V) | B(V)(E - V), relative |
|---|---|---|---|
| -80 | 0.002 | 0.024 | 0.180 |
| -70 | 0.011 | 0.044 | 0.288 |
| -60 | 0.047 | 0.080 | 0.441 |
| -50 | 0.182 | 0.139 | 0.640 |
| -40 | 0.500 | 0.230 | 0.850 |
| -30 | 0.818 | 0.357 | 0.990 |
| -20 | 0.953 | 0.508 | 0.939 |
| -10 | 0.989 | 0.658 | 0.607 |
| 0 | 0.998 | 0.781 | 0.000 |

Coincidence: a probe at t0 and a 50 ms depolarisation from -70 to -20 mV starting at t0 + delta. Charge over the open-gate charge; at rest the engine gives 0.011 and the biology 0.288.

| delta (ms) | Engine | Biology |
|---|---|---|
| -100 | 0.011 | 0.288 |
| -75 | 0.011 | 0.288 |
| -50 | 0.953 | 0.311 |
| -40 | 0.953 | 0.371 |
| -25 | 0.953 | 0.450 |
| -10 | 0.953 | 0.519 |
| 0 | 0.011 | 0.550 |
| 10 | 0.011 | 0.525 |
| 25 | 0.011 | 0.492 |
| 50 | 0.011 | 0.447 |
| 75 | 0.011 | 0.412 |
| 100 | 0.011 | 0.384 |

- Depolarisation 25 ms after the spike: charge x1.00 of rest in the engine, x1.71 in the biology.
- Depolarisation 25 ms before the spike: x86.70 in the engine, x1.57 in the biology.
- Asymmetry of the extra charge ((after - before) / total): engine -1.00, biology 0.24.
- Largest coincidence difference: 0.641 of the open-gate charge.
- Engine against biology on `steps-heldout`: NRMSE 33.7 %.
- Engine against biology on `ramp`: NRMSE 26.1 %.
- Engine against biology on `plateau-heldout`: NRMSE 24.7 %.
- Engine against biology on `ou-45`: NRMSE 34.5 %.

## Codes

| Design | f_clk (Hz) | SYS/CAB div | steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | gate stage | violations |
|---|---|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| host-gate/12-bit/synced | 1000.0 | 32/500 | 1 | 14 | 199 | 2 | 0.990050 / 0.990040 | 1.5 | host | 0 |
| host-gate/12-bit/free | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| lut-gate/16-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.010 | 0 |
| lut-gate/12-bit/synced | 500.0 | 64/500 | 2 | 29 | 198 | 4 | 0.990050 / 0.990040 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.010 | 0 |
| pwl-gate/16-bit/synced | 125.0 | 256/500 | 8 | 157 | 252 | 21 | 0.990050 / 0.990037 | 1.5 | PWL 0.5000 + 1.2792 x; vm -40.0 +- 48.2 mV; transfer error 0.060 | 0 |
| comparator-gate/16-bit/synced | 83.3 | 384/500 | 12 | 107 | 110 | 14 | 0.990050 / 0.990050 | 1.5 | comparator at x = 0.0001; vm -40.0 +- 48.2 mV; transfer error 0.500 | 0 |
| ungated/16-bit/synced | 1000.0 | 32/500 | 1 | 14 | 199 | 2 | 0.990050 / 0.990040 | 1.5 | host | 0 |
| bio/host/16-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| bio/host/12-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| bio/lut/16-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.017 | 0 |
| bio/lut/12-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.017 | 0 |
| bio/lut/16-bit/synced/one-point | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.017 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12- and 16-bit converters are ASSUMED external parts
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise, the measured integrator leak per section
- TransferFunction and Multiplier CAMs: 8-bit SAR on one operand, gain set by a capacitor ratio; neither is decoded on the Pi.Ka, and their accuracy beyond that is not modelled (ASSUMED)
- the gate stage runs on a fast CAB clock: its conversion delay (tens of us) is ignored (ASSUMED)
- the section is read by the host at the end of each engine step (one step of pipeline latency)
- biology: Jahr and Stevens (1990) Mg2+ block, [Mg2+] 1 mM, reversal 0 mV, conductance with the engine's NMDA decay and deposits (no rise time); PROPOSED reference
