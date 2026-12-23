# Synaptic-filter kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_synaptic_filter` at dt = 1 ms, tau AMPA/NMDA/GABA = 5/300/10 ms, NMDA ratio 0.25, gate sensitivity 0.04. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Shape | Gate | Sum | tau max | Rest offset | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | 32000 / 500 / 16000 | 8/8 | 0/8 | 3.21 % | 39.52 % | 1.43 % | 0.059 | 1.54 % | 139.81 % | 0.75 % | 1 (analogue I/O cells) |
| step-locked/host-sum/12-bit/synced | 1000 / 500 / 8000 | 8/8 | 0/8 | 1.90 % | 23.41 % | 1.46 % | 0.068 | 0.50 % | 106.49 % | 0.78 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit/synced | 2000 / 83 / 4000 | 8/8 | 2/8 | 2.28 % | 25.57 % | 1.51 % | 0.094 | 0.69 % | n/a | 0.14 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit | 32000 / 500 / 16000 | 8/8 | 5/8 | 3.17 % | 23.20 % | 1.51 % | 0.010 | 1.46 % | 3.48 % | 0.06 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit/synced | 32000 / 167 / 8000 | 8/8 | 8/8 | 1.60 % | 3.02 % | 0.73 % | 0.009 | 0.37 % | 1.28 % | 0.04 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/16-bit/synced | 4000 / 125 / 4000 | 8/8 | 8/8 | 1.74 % | 1.89 % | 1.01 % | 0.012 | 0.22 % | n/a | 0.03 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-16-bit/synced | 2000 / 67 / 8000 | 8/8 | 8/8 | 2.57 % | 4.52 % | 1.32 % | 0.031 | 0.43 % | n/a | 0.07 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/14-bit/synced | 32000 / 83 / 8000 | 8/8 | 8/8 | 2.22 % | 4.37 % | 1.35 % | 0.022 | 0.45 % | n/a | 0.12 % | 1 (analogue I/O cells) |
| step-locked/host-sum/8-10-bit | 32000 / 500 / 16000 | 8/8 | 0/8 | 3.12 % | 110.69 % | 2.26 % | 0.387 | 2.28 % | 581.74 % | 0.25 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit | 32000 / 500 / 16000 | 8/8 | 2/8 | 3.28 % | 30.32 % | 1.66 % | 0.056 | 1.57 % | n/a | 0.66 % | 1 (analogue I/O cells) |
| shared-clock/host-sum/12-bit | 500 / 500 / 500 | 2/8 | 0/8 | 5.90 % | 36.26 % | 3.87 % | 0.200 | 1.47 % | 149.00 % | 0.83 % | 1 (analogue I/O cells) |
| fast-clock/host-sum/12-bit | 1000000 / 1000000 / 1000000 | 0/8 | 0/8 | 48.57 % | 132.79 % | 6.54 % | 0.848 | 2.65 % | inf % | 0.86 % | 1 (analogue I/O cells) |
| step-locked/ungated/12-bit | 32000 / 4000 / 16000 | 0/8 | 0/8 | 21.31 % | 116.59 % | 3.48 % | 0.613 | 1.43 % | 80.09 % | 2.11 % | 1 (analogue I/O cells) |

Thresholds: functional NRMSE <= 5 %; biological charge, shape, summation and tau <= 5 %, gate error <= 0.05 of the open-gate NMDA charge.

## Codes

| Design | Branch | f_clk (Hz) | SYS/CAB div | Cin | Cint | Cout | step decay (engine / codes) | violations |
|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/host-sum/12-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/host-sum/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905108 | 0 |
| step-locked/host-sum/12-bit/synced | ampa | 1000.0 | 32/500 | 82 | 131 | 29 | 0.818731 / 0.818740 | 0 |
| step-locked/host-sum/12-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 0 |
| step-locked/host-sum/12-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904825 | 0 |
| step-locked/analogue-sum/12-bit/synced | ampa | 2000.0 | 16/500 | 74 | 247 | 26 | 0.818731 / 0.818588 | 0 |
| step-locked/analogue-sum/12-bit/synced | nmda | 83.3 | 384/500 | 68 | 221 | 9 | 0.996672 / 0.996670 | 0 |
| step-locked/analogue-sum/12-bit/synced | gaba | 4000.0 | 8/500 | 43 | 237 | 6 | 0.904837 / 0.904825 | 0 |
| step-locked/host-sum/16-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/host-sum/16-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/host-sum/16-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905108 | 0 |
| step-locked/host-sum/16-bit/synced | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/host-sum/16-bit/synced | nmda | 166.7 | 192/500 | 37 | 248 | 5 | 0.996672 / 0.996671 | 0 |
| step-locked/host-sum/16-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904825 | 0 |
| step-locked/analogue-sum/16-bit/synced | ampa | 4000.0 | 8/500 | 34 | 234 | 12 | 0.818731 / 0.818690 | 0 |
| step-locked/analogue-sum/16-bit/synced | nmda | 125.0 | 256/500 | 45 | 223 | 6 | 0.996672 / 0.996678 | 0 |
| step-locked/analogue-sum/16-bit/synced | gaba | 4000.0 | 8/500 | 43 | 237 | 6 | 0.904837 / 0.904825 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | ampa | 2000.0 | 16/500 | 74 | 247 | 26 | 0.818731 / 0.818588 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | nmda | 66.7 | 480/500 | 98 | 254 | 13 | 0.996672 / 0.996670 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904825 | 0 |
| step-locked/analogue-sum/14-bit/synced | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/analogue-sum/14-bit/synced | nmda | 83.3 | 384/500 | 68 | 221 | 9 | 0.996672 / 0.996670 | 0 |
| step-locked/analogue-sum/14-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904825 | 0 |
| step-locked/host-sum/8-10-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/host-sum/8-10-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/host-sum/8-10-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905108 | 0 |
| step-locked/analogue-sum/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/analogue-sum/12-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| step-locked/analogue-sum/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905108 | 0 |
| shared-clock/host-sum/12-bit | ampa | 500.0 | 64/500 | 255 | 183 | 90 | 0.818731 / 0.818731 | 1 |
| shared-clock/host-sum/12-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996670 | 1 |
| shared-clock/host-sum/12-bit | gaba | 500.0 | 64/500 | 219 | 131 | 29 | 0.904837 / 0.904837 | 1 |
| fast-clock/host-sum/12-bit | ampa | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.818731 / 0.019962 | 1 |
| fast-clock/host-sum/12-bit | nmda | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.996672 / 0.019962 | 1 |
| fast-clock/host-sum/12-bit | gaba | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.904837 / 0.019962 | 1 |
| step-locked/ungated/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819230 | 0 |
| step-locked/ungated/12-bit | nmda | 4000.0 | 8/500 | 2 | 255 | 1 | 0.996672 / 0.984459 | 1 |
| step-locked/ungated/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905108 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12-, 14- and 16-bit converters are ASSUMED external parts; the 8-bit input uses the chip's LUT path (measured gain within 0.9 %), the 10-bit ADC is ASSUMED (MCP3008 class)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise
- branch outputs read by the host at the end of each engine step (one step of pipeline latency)
- SumInv is not in any decoded public design (analogue-sum designs are ASSUMED layouts)
