# Synaptic-filter kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_synaptic_filter` at dt = 1 ms, tau AMPA/NMDA/GABA = 50/300/50 ms, NMDA ratio 0.25, gate sensitivity 0.04. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Shape | Gate | Sum | tau max | Rest offset | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | 4000 / 333 / 4000 | 8/8 | 0/8 | 2.49 % | 8.21 % | 1.26 % | 0.130 | 2.06 % | 108.09 % | 0.48 % | 1 (analogue I/O cells) |
| step-locked/host-sum/12-bit/synced | 1000 / 500 / 4000 | 8/8 | 1/8 | 1.67 % | 9.27 % | 1.48 % | 0.059 | 0.41 % | 103.53 % | 0.96 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit/synced | 4000 / 333 / 250 | 8/8 | 3/8 | 4.74 % | 8.66 % | 4.71 % | 0.095 | 0.47 % | n/a | 0.56 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit | 4000 / 500 / 4000 | 8/8 | 4/8 | 3.95 % | 14.27 % | 1.59 % | 0.242 | 1.96 % | 3.69 % | 0.10 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit/synced | 1000 / 250 / 2000 | 8/8 | 8/8 | 1.78 % | 1.02 % | 1.56 % | 0.012 | 0.20 % | 2.96 % | 0.08 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/16-bit/synced | 1000 / 500 / 4000 | 8/8 | 8/8 | 1.55 % | 1.85 % | 1.42 % | 0.018 | 0.13 % | n/a | 0.09 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-16-bit/synced | 1000 / 500 / 4000 | 8/8 | 8/8 | 1.55 % | 1.84 % | 1.42 % | 0.019 | 0.13 % | n/a | 0.09 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/14-bit/synced | 4000 / 250 / 2000 | 8/8 | 8/8 | 1.17 % | 2.37 % | 0.98 % | 0.017 | 0.23 % | n/a | 0.31 % | 1 (analogue I/O cells) |
| step-locked/host-sum/8-10-bit | 4000 / 500 / 4000 | 8/8 | 0/8 | 3.91 % | 38.93 % | 2.28 % | 0.406 | 2.08 % | 1141.42 % | 0.58 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit | 4000 / 333 / 4000 | 8/8 | 1/8 | 2.44 % | 12.29 % | 1.34 % | 0.099 | 2.02 % | n/a | 0.55 % | 1 (analogue I/O cells) |
| shared-clock/host-sum/12-bit | 1000 / 1000 / 1000 | 4/8 | 0/8 | 7.40 % | 17.92 % | 1.98 % | 0.194 | 2.80 % | 225.11 % | 1.68 % | 1 (analogue I/O cells) |
| fast-clock/host-sum/12-bit | 1000000 / 1000000 / 1000000 | 0/8 | 0/8 | 53.96 % | 110.50 % | 13.82 % | 1.298 | 2.17 % | inf % | 1.18 % | 1 (analogue I/O cells) |
| step-locked/ungated/12-bit | 4000 / 4000 / 4000 | 0/8 | 0/8 | 12.03 % | 47.66 % | 3.79 % | 0.633 | 2.06 % | 81.72 % | 1.76 % | 1 (analogue I/O cells) |

Thresholds: functional NRMSE <= 5 %; biological charge, shape, summation and tau <= 5 %, gate error <= 0.05 of the open-gate NMDA charge.

## Codes

| Design | Branch | f_clk (Hz) | SYS/CAB div | Cin | Cint | Cout | step decay (engine / codes) | violations |
|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/host-sum/12-bit | nmda | 333.3 | 128/375 | 15 | 199 | 2 | 0.996672 / 0.996672 | 1 |
| step-locked/host-sum/12-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/host-sum/12-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980198 | 0 |
| step-locked/host-sum/12-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/host-sum/12-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/12-bit/synced | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/12-bit/synced | nmda | 333.3 | 128/375 | 15 | 199 | 2 | 0.996672 / 0.996672 | 0 |
| step-locked/analogue-sum/12-bit/synced | gaba | 250.0 | 128/500 | 255 | 252 | 21 | 0.980199 / 0.980188 | 0 |
| step-locked/host-sum/16-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/host-sum/16-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 1 |
| step-locked/host-sum/16-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/host-sum/16-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980198 | 0 |
| step-locked/host-sum/16-bit/synced | nmda | 250.0 | 128/500 | 15 | 149 | 2 | 0.996672 / 0.996672 | 0 |
| step-locked/host-sum/16-bit/synced | gaba | 2000.0 | 16/500 | 27 | 199 | 2 | 0.980199 / 0.980199 | 0 |
| step-locked/analogue-sum/16-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980198 | 0 |
| step-locked/analogue-sum/16-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/analogue-sum/16-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980198 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/14-bit/synced | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/14-bit/synced | nmda | 250.0 | 128/500 | 15 | 149 | 2 | 0.996672 / 0.996672 | 0 |
| step-locked/analogue-sum/14-bit/synced | gaba | 2000.0 | 16/500 | 27 | 199 | 2 | 0.980199 / 0.980199 | 0 |
| step-locked/host-sum/8-10-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/host-sum/8-10-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 1 |
| step-locked/host-sum/8-10-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/12-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/analogue-sum/12-bit | nmda | 333.3 | 128/375 | 15 | 199 | 2 | 0.996672 / 0.996672 | 1 |
| step-locked/analogue-sum/12-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| shared-clock/host-sum/12-bit | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980198 | 1 |
| shared-clock/host-sum/12-bit | nmda | 1000.0 | 32/500 | 6 | 255 | 1 | 0.996672 / 0.996094 | 2 |
| shared-clock/host-sum/12-bit | gaba | 1000.0 | 32/500 | 55 | 198 | 4 | 0.980199 / 0.980198 | 1 |
| fast-clock/host-sum/12-bit | ampa | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.980199 / 0.019963 | 1 |
| fast-clock/host-sum/12-bit | nmda | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.996672 / 0.019963 | 1 |
| fast-clock/host-sum/12-bit | gaba | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.980199 / 0.019963 | 1 |
| step-locked/ungated/12-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980248 | 0 |
| step-locked/ungated/12-bit | nmda | 4000.0 | 8/500 | 2 | 255 | 1 | 0.996672 / 0.984466 | 1 |
| step-locked/ungated/12-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980248 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12-, 14- and 16-bit converters are ASSUMED external parts; the 8-bit input uses the chip's LUT path (measured gain within 0.9 %), the 10-bit ADC is ASSUMED (MCP3008 class)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise
- branch outputs read by the host at the end of each engine step (one step of pipeline latency)
- SumInv is not in any decoded public design (analogue-sum designs are ASSUMED layouts)
