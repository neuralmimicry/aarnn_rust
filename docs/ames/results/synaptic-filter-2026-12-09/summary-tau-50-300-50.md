# Synaptic-filter kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_synaptic_filter` at dt = 1 ms, tau AMPA/NMDA/GABA = 50/300/50 ms, NMDA ratio 0.25, gate sensitivity 0.04. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Shape | Gate | Sum | tau max | Rest offset | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | 4000 / 500 / 4000 | 8/8 | 0/8 | 4.00 % | 15.89 % | 1.64 % | 0.222 | 1.99 % | 87.43 % | 0.66 % | 1 (analogue I/O cells) |
| step-locked/host-sum/12-bit/synced | 250 / 333 / 4000 | 0/8 | 0/8 | 5.52 % | 14.59 % | 4.61 % | 0.121 | 1.50 % | 165.94 % | 0.77 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit/synced | 4000 / 333 / 500 | 8/8 | 3/8 | 2.97 % | 12.36 % | 2.92 % | 0.107 | 0.50 % | n/a | 0.53 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit | 4000 / 500 / 4000 | 8/8 | 5/8 | 3.93 % | 14.16 % | 1.58 % | 0.235 | 1.96 % | 3.30 % | 0.10 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit/synced | 1000 / 167 / 2000 | 8/8 | 8/8 | 1.91 % | 1.48 % | 1.48 % | 0.011 | 0.20 % | 2.03 % | 0.08 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/16-bit/synced | 1000 / 500 / 4000 | 8/8 | 8/8 | 1.55 % | 2.10 % | 1.42 % | 0.013 | 0.13 % | n/a | 0.10 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-16-bit/synced | 1000 / 500 / 4000 | 8/8 | 8/8 | 1.55 % | 2.09 % | 1.42 % | 0.014 | 0.13 % | n/a | 0.10 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/14-bit/synced | 1000 / 167 / 4000 | 8/8 | 8/8 | 1.91 % | 3.37 % | 1.48 % | 0.018 | 0.23 % | n/a | 0.24 % | 1 (analogue I/O cells) |
| step-locked/host-sum/8-10-bit | 4000 / 500 / 4000 | 8/8 | 0/8 | 3.91 % | 36.62 % | 2.23 % | 0.397 | 2.08 % | 957.92 % | 0.58 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit | 4000 / 500 / 4000 | 8/8 | 0/8 | 4.01 % | 17.14 % | 1.71 % | 0.240 | 2.00 % | n/a | 0.63 % | 1 (analogue I/O cells) |
| shared-clock/host-sum/12-bit | 1000 / 1000 / 1000 | 4/8 | 0/8 | 7.40 % | 18.20 % | 1.98 % | 0.194 | 2.80 % | 208.65 % | 1.67 % | 1 (analogue I/O cells) |
| fast-clock/host-sum/12-bit | 1000000 / 1000000 / 1000000 | 0/8 | 0/8 | 53.96 % | 110.50 % | 13.82 % | 1.298 | 2.17 % | inf % | 1.18 % | 1 (analogue I/O cells) |
| step-locked/ungated/12-bit | 4000 / 4000 / 4000 | 0/8 | 0/8 | 12.04 % | 47.93 % | 3.79 % | 0.633 | 2.06 % | 81.72 % | 1.75 % | 1 (analogue I/O cells) |

Thresholds: functional NRMSE <= 5 %; biological charge, shape, summation and tau <= 5 %, gate error <= 0.05 of the open-gate NMDA charge.

## Codes

| Design | Branch | f_clk (Hz) | SYS/CAB div | Cin | Cint | Cout | step decay (engine / codes) | violations |
|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/host-sum/12-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/host-sum/12-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/host-sum/12-bit/synced | ampa | 250.0 | 128/500 | 120 | 252 | 21 | 0.980199 / 0.980181 | 0 |
| step-locked/host-sum/12-bit/synced | nmda | 333.3 | 96/500 | 7 | 100 | 1 | 0.996672 / 0.996669 | 0 |
| step-locked/host-sum/12-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/analogue-sum/12-bit/synced | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/analogue-sum/12-bit/synced | nmda | 333.3 | 96/500 | 7 | 100 | 1 | 0.996672 / 0.996669 | 0 |
| step-locked/analogue-sum/12-bit/synced | gaba | 500.0 | 64/500 | 138 | 245 | 10 | 0.980199 / 0.980188 | 0 |
| step-locked/host-sum/16-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/host-sum/16-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/host-sum/16-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/host-sum/16-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980188 | 0 |
| step-locked/host-sum/16-bit/synced | nmda | 166.7 | 192/500 | 37 | 248 | 5 | 0.996672 / 0.996671 | 0 |
| step-locked/host-sum/16-bit/synced | gaba | 2000.0 | 16/500 | 27 | 199 | 2 | 0.980199 / 0.980189 | 0 |
| step-locked/analogue-sum/16-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980188 | 0 |
| step-locked/analogue-sum/16-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 0 |
| step-locked/analogue-sum/16-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980188 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/analogue-sum/14-bit/synced | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980188 | 0 |
| step-locked/analogue-sum/14-bit/synced | nmda | 166.7 | 192/500 | 37 | 248 | 5 | 0.996672 / 0.996671 | 0 |
| step-locked/analogue-sum/14-bit/synced | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/host-sum/8-10-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/host-sum/8-10-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/host-sum/8-10-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/analogue-sum/12-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/analogue-sum/12-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/analogue-sum/12-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| shared-clock/host-sum/12-bit | ampa | 1000.0 | 32/500 | 22 | 198 | 4 | 0.980199 / 0.980188 | 1 |
| shared-clock/host-sum/12-bit | nmda | 1000.0 | 32/500 | 6 | 255 | 1 | 0.996672 / 0.996086 | 2 |
| shared-clock/host-sum/12-bit | gaba | 1000.0 | 32/500 | 55 | 198 | 4 | 0.980199 / 0.980188 | 1 |
| fast-clock/host-sum/12-bit | ampa | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.980199 / 0.019962 | 1 |
| fast-clock/host-sum/12-bit | nmda | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.996672 / 0.019962 | 1 |
| fast-clock/host-sum/12-bit | gaba | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.980199 / 0.019962 | 1 |
| step-locked/ungated/12-bit | ampa | 4000.0 | 8/500 | 6 | 200 | 1 | 0.980199 / 0.980238 | 0 |
| step-locked/ungated/12-bit | nmda | 4000.0 | 8/500 | 2 | 255 | 1 | 0.996672 / 0.984459 | 1 |
| step-locked/ungated/12-bit | gaba | 4000.0 | 8/500 | 14 | 200 | 1 | 0.980199 / 0.980238 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12-, 14- and 16-bit converters are ASSUMED external parts; the 8-bit input uses the chip's LUT path (measured gain within 0.9 %), the 10-bit ADC is ASSUMED (MCP3008 class)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise
- branch outputs read by the host at the end of each engine step (one step of pipeline latency)
- SumInv is not in any decoded public design (analogue-sum designs are ASSUMED layouts)
