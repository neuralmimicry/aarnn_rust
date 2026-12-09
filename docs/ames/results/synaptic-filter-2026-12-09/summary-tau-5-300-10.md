# Synaptic-filter kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_synaptic_filter` at dt = 1 ms, tau AMPA/NMDA/GABA = 5/300/10 ms, NMDA ratio 0.25, gate sensitivity 0.04. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Shape | Gate | Sum | tau max | Rest offset | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | 32000 / 333 / 16000 | 8/8 | 0/8 | 1.99 % | 33.79 % | 1.21 % | 0.083 | 0.56 % | 118.92 % | 0.10 % | 1 (analogue I/O cells) |
| step-locked/host-sum/12-bit/synced | 1000 / 500 / 8000 | 8/8 | 0/8 | 1.90 % | 20.50 % | 1.46 % | 0.064 | 0.51 % | 103.53 % | 0.86 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit/synced | 1000 / 500 / 8000 | 8/8 | 2/8 | 1.91 % | 34.14 % | 1.46 % | 0.096 | 0.57 % | n/a | 0.58 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit | 32000 / 500 / 16000 | 8/8 | 4/8 | 3.17 % | 23.29 % | 1.51 % | 0.011 | 1.47 % | 4.20 % | 0.06 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit/synced | 2000 / 250 / 2000 | 8/8 | 8/8 | 1.53 % | 2.49 % | 1.07 % | 0.008 | 0.30 % | 1.40 % | 0.04 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/16-bit/synced | 1000 / 333 / 16000 | 8/8 | 8/8 | 1.99 % | 3.63 % | 1.41 % | 0.010 | 0.17 % | n/a | 0.04 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-16-bit/synced | 1000 / 500 / 16000 | 8/8 | 7/8 | 1.90 % | 7.10 % | 1.41 % | 0.018 | 0.19 % | n/a | 0.08 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/14-bit/synced | 16000 / 500 / 8000 | 8/8 | 7/8 | 0.92 % | 8.81 % | 0.62 % | 0.018 | 0.29 % | n/a | 0.13 % | 1 (analogue I/O cells) |
| step-locked/host-sum/8-10-bit | 32000 / 500 / 16000 | 8/8 | 0/8 | 3.12 % | 114.93 % | 2.31 % | 0.424 | 2.29 % | 646.69 % | 0.25 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit | 32000 / 333 / 16000 | 8/8 | 2/8 | 2.01 % | 34.11 % | 1.20 % | 0.062 | 0.47 % | n/a | 0.62 % | 1 (analogue I/O cells) |
| shared-clock/host-sum/12-bit | 500 / 500 / 500 | 2/8 | 0/8 | 5.90 % | 36.49 % | 3.87 % | 0.200 | 1.47 % | 162.68 % | 0.85 % | 1 (analogue I/O cells) |
| fast-clock/host-sum/12-bit | 1000000 / 1000000 / 1000000 | 0/8 | 0/8 | 48.57 % | 132.79 % | 6.54 % | 0.848 | 2.65 % | inf % | 0.86 % | 1 (analogue I/O cells) |
| step-locked/ungated/12-bit | 32000 / 4000 / 16000 | 0/8 | 0/8 | 21.31 % | 115.38 % | 3.48 % | 0.613 | 1.42 % | 80.09 % | 2.11 % | 1 (analogue I/O cells) |

Thresholds: functional NRMSE <= 5 %; biological charge, shape, summation and tau <= 5 %, gate error <= 0.05 of the open-gate NMDA charge.

## Codes

| Design | Branch | f_clk (Hz) | SYS/CAB div | Cin | Cint | Cout | step decay (engine / codes) | violations |
|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/12-bit | nmda | 333.3 | 128/375 | 15 | 199 | 2 | 0.996672 / 0.996672 | 1 |
| step-locked/host-sum/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/host-sum/12-bit/synced | ampa | 1000.0 | 32/500 | 88 | 140 | 31 | 0.818731 / 0.818713 | 0 |
| step-locked/host-sum/12-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/host-sum/12-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/analogue-sum/12-bit/synced | ampa | 1000.0 | 32/500 | 88 | 140 | 31 | 0.818731 / 0.818713 | 0 |
| step-locked/analogue-sum/12-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/analogue-sum/12-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/host-sum/16-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/16-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 1 |
| step-locked/host-sum/16-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/host-sum/16-bit/synced | ampa | 2000.0 | 16/500 | 74 | 247 | 26 | 0.818731 / 0.818594 | 0 |
| step-locked/host-sum/16-bit/synced | nmda | 250.0 | 128/500 | 15 | 149 | 2 | 0.996672 / 0.996672 | 0 |
| step-locked/host-sum/16-bit/synced | gaba | 2000.0 | 16/500 | 86 | 234 | 12 | 0.904837 / 0.904819 | 0 |
| step-locked/analogue-sum/16-bit/synced | ampa | 1000.0 | 32/500 | 88 | 140 | 31 | 0.818731 / 0.818713 | 0 |
| step-locked/analogue-sum/16-bit/synced | nmda | 333.3 | 128/375 | 15 | 199 | 2 | 0.996672 / 0.996672 | 0 |
| step-locked/analogue-sum/16-bit/synced | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | ampa | 1000.0 | 32/500 | 88 | 140 | 31 | 0.818731 / 0.818713 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/analogue-sum/14-bit/synced | ampa | 16000.0 | 2/500 | 6 | 159 | 2 | 0.818731 / 0.818729 | 0 |
| step-locked/analogue-sum/14-bit/synced | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 0 |
| step-locked/analogue-sum/14-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/host-sum/8-10-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/8-10-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 1 |
| step-locked/host-sum/8-10-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/analogue-sum/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/analogue-sum/12-bit | nmda | 333.3 | 128/375 | 15 | 199 | 2 | 0.996672 / 0.996672 | 1 |
| step-locked/analogue-sum/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| shared-clock/host-sum/12-bit | ampa | 500.0 | 64/500 | 255 | 244 | 120 | 0.818731 / 0.818737 | 1 |
| shared-clock/host-sum/12-bit | nmda | 500.0 | 64/500 | 7 | 150 | 1 | 0.996672 / 0.996683 | 1 |
| shared-clock/host-sum/12-bit | gaba | 500.0 | 64/500 | 234 | 140 | 31 | 0.904837 / 0.904828 | 1 |
| fast-clock/host-sum/12-bit | ampa | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.818731 / 0.019963 | 1 |
| fast-clock/host-sum/12-bit | nmda | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.996672 / 0.019963 | 1 |
| fast-clock/host-sum/12-bit | gaba | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.904837 / 0.019963 | 1 |
| step-locked/ungated/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/ungated/12-bit | nmda | 4000.0 | 8/500 | 2 | 255 | 1 | 0.996672 / 0.984466 | 1 |
| step-locked/ungated/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12-, 14- and 16-bit converters are ASSUMED external parts; the 8-bit input uses the chip's LUT path (measured gain within 0.9 %), the 10-bit ADC is ASSUMED (MCP3008 class)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise
- branch outputs read by the host at the end of each engine step (one step of pipeline latency)
- SumInv is not in any decoded public design (analogue-sum designs are ASSUMED layouts)
