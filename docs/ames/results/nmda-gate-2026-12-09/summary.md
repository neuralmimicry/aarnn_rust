# NMDA voltage gate on the AN231E04 (SIMULATED)

Reference: the NMDA branch of `apply_synaptic_filter` at dt = 1 ms, tau 100 ms, NMDA ratio 0.25, gate 1 / (1 + exp(-0.04 (V + 40))) on each deposit. Biology (PROPOSED): Jahr-Stevens Mg2+ block, [Mg2+] 1 mM, reversal 0 mV, `I = g B(V) (E - V)` relative to its peak at -27.0 mV. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances. All metrics are PROPOSED.

| Design | Target | Clock (Hz) | Functional | Biological | Worst ratio | NRMSE max | Charge | Shape | tau | Gate | Coincidence | vs Mg2+ block: func / bio | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | engine | 2000.0 | 8/8 | 8/8 | 0.72 | 1.37 % | 2.52 % | 1.17 % | 3.62 % | 0.009 | 0.010 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| host-gate/12-bit/synced | engine | 2000.0 | 8/8 | 4/8 | 2.61 | 3.57 % | 12.13 % | 2.64 % | 13.05 % | 0.020 | 0.021 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| host-gate/12-bit/free | engine | 2000.0 | 5/8 | 2/8 | 3.93 | 10.19 % | 11.74 % | 3.70 % | 7.84 % | 0.019 | 0.196 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| lut-gate/16-bit/synced | engine | 1000.0 | 8/8 | 8/8 | 0.42 | 2.11 % | 0.87 % | 2.07 % | 1.14 % | 0.007 | 0.010 | 0/8 / 0/8 | 1 (the chip's one LUT) |
| lut-gate/12-bit/synced | engine | 2000.0 | 8/8 | 2/8 | 2.58 | 3.09 % | 11.52 % | 2.55 % | 12.90 % | 0.026 | 0.030 | 0/8 / 0/8 | 1 (the chip's one LUT) |
| pwl-gate/16-bit/synced | engine | 1000.0 | 8/8 | 8/8 | 0.83 | 2.35 % | 4.15 % | 2.31 % | 1.09 % | 0.024 | 0.029 | 0/8 / 0/8 | 2 (op-amps) |
| comparator-gate/16-bit/synced | engine | 1000.0 | 0/8 | 0/8 | inf | 38.06 % | 100.33 % | 29.02 % | inf % | 0.500 | 0.315 | 0/8 / 0/8 | 2 (analogue I/O cells) |
| ungated/16-bit/synced | engine | 1000.0 | 0/8 | 0/8 | 81.37 | 116.21 % | 406.84 % | 117.24 % | 0.45 % | 0.825 | 0.771 | 0/8 / 0/8 | 3 (analogue I/O cells) |
| bio/host/16-bit/synced | biology | 2000.0 | 8/8 | 8/8 | 0.21 | 1.03 % | 0.62 % | 1.03 % | 0.68 % | 0.008 | 0.004 | 8/8 / 8/8 | 3 (analogue I/O cells) |
| bio/host/12-bit/synced | biology | 2000.0 | 8/8 | 8/8 | 0.53 | 1.24 % | 2.22 % | 1.13 % | 1.85 % | 0.026 | 0.009 | 8/8 / 8/8 | 3 (analogue I/O cells) |
| bio/lut/16-bit/synced | biology | 2000.0 | 8/8 | 8/8 | 0.26 | 1.04 % | 0.79 % | 1.04 % | 0.65 % | 0.013 | 0.008 | 8/8 / 8/8 | 1 (the chip's one LUT) |
| bio/lut/12-bit/synced | biology | 2000.0 | 8/8 | 1/8 | 2.65 | 2.79 % | 12.95 % | 2.77 % | 13.24 % | 0.027 | 0.024 | 8/8 / 1/8 | 1 (the chip's one LUT) |
| bio/lut/16-bit/synced/one-point | biology | 2000.0 | 8/8 | 2/8 | 3.14 | 2.68 % | 0.79 % | 1.04 % | 0.65 % | 0.157 | 0.057 | 8/8 / 2/8 | 1 (the chip's one LUT) |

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
| -50 | 0.690 | 0.311 |
| -40 | 0.690 | 0.371 |
| -25 | 0.690 | 0.450 |
| -10 | 0.690 | 0.519 |
| 0 | 0.231 | 0.550 |
| 10 | 0.231 | 0.525 |
| 25 | 0.231 | 0.492 |
| 50 | 0.231 | 0.447 |
| 75 | 0.231 | 0.412 |
| 100 | 0.231 | 0.384 |

- Depolarisation 25 ms after the spike: charge x1.00 of rest in the engine, x1.71 in the biology.
- Depolarisation 25 ms before the spike: x2.98 in the engine, x1.57 in the biology.
- Asymmetry of the extra charge ((after - before) / total): engine -1.00, biology 0.24.
- Largest coincidence difference: 0.379 of the open-gate charge.
- Engine against biology on `steps-heldout`: NRMSE 26.0 %.
- Engine against biology on `ramp`: NRMSE 20.9 %.
- Engine against biology on `plateau-heldout`: NRMSE 20.9 %.
- Engine against biology on `ou-45`: NRMSE 27.2 %.

## Codes

| Design | f_clk (Hz) | SYS/CAB div | steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | gate stage | violations |
|---|---|---|---|---|---|---|---|---|---|---|
| host-gate/16-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| host-gate/12-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| host-gate/12-bit/free | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | host | 0 |
| lut-gate/16-bit/synced | 1000.0 | 32/500 | 1 | 14 | 199 | 2 | 0.990050 / 0.990040 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.006 | 0 |
| lut-gate/12-bit/synced | 2000.0 | 16/500 | 1 | 7 | 200 | 1 | 0.990050 / 0.990065 | 1.5 | LUT; vm -40.0 +- 48.2 mV; transfer error 0.006 | 0 |
| pwl-gate/16-bit/synced | 1000.0 | 32/500 | 1 | 14 | 199 | 2 | 0.990050 / 0.990040 | 1.5 | PWL 0.5000 + 0.4101 x; vm -40.0 +- 48.2 mV; transfer error 0.023 | 0 |
| comparator-gate/16-bit/synced | 1000.0 | 32/500 | 1 | 14 | 199 | 2 | 0.990050 / 0.990040 | 1.5 | comparator at x = 0.0001; vm -40.0 +- 48.2 mV; transfer error 0.500 | 0 |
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
