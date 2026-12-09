# Synaptic-filter kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_synaptic_filter` at dt = 1 ms, tau AMPA/NMDA/GABA = 5/100/10 ms, NMDA ratio 0.25, gate sensitivity 0.04. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Shape | Gate | Sum | tau max | Rest offset | Per chip |
|---|---|---|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | 32000 / 2000 / 16000 | 8/8 | 4/8 | 1.66 % | 6.85 % | 0.37 % | 0.363 | 0.33 % | 9.16 % | 0.31 % | 1 (analogue I/O cells) |
| step-locked/host-sum/12-bit/synced | 8000 / 2000 / 8000 | 8/8 | 5/8 | 0.61 % | 3.88 % | 0.49 % | 0.026 | 0.21 % | 7.54 % | 0.26 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit/synced | 8000 / 2000 / 8000 | 8/8 | 7/8 | 0.62 % | 6.06 % | 0.49 % | 0.023 | 0.27 % | n/a | 0.31 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit | 32000 / 2000 / 16000 | 8/8 | 6/8 | 1.65 % | 3.36 % | 0.36 % | 0.354 | 0.34 % | 2.87 % | 0.04 % | 1 (analogue I/O cells) |
| step-locked/host-sum/16-bit/synced | 32000 / 2000 / 8000 | 8/8 | 8/8 | 0.68 % | 3.33 % | 0.37 % | 0.013 | 0.23 % | 2.84 % | 0.05 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/16-bit/synced | 32000 / 2000 / 8000 | 8/8 | 8/8 | 0.68 % | 3.30 % | 0.37 % | 0.014 | 0.23 % | n/a | 0.05 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-16-bit/synced | 32000 / 2000 / 8000 | 8/8 | 8/8 | 0.68 % | 3.29 % | 0.37 % | 0.014 | 0.23 % | n/a | 0.05 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/14-bit/synced | 32000 / 2000 / 8000 | 8/8 | 8/8 | 0.68 % | 3.34 % | 0.37 % | 0.014 | 0.24 % | n/a | 0.10 % | 1 (analogue I/O cells) |
| step-locked/host-sum/8-10-bit | 32000 / 2000 / 16000 | 8/8 | 0/8 | 1.63 % | 34.38 % | 0.86 % | 0.301 | 0.80 % | 199.21 % | 0.23 % | 1 (analogue I/O cells) |
| step-locked/analogue-sum/12-bit | 32000 / 2000 / 16000 | 8/8 | 3/8 | 1.67 % | 8.91 % | 0.41 % | 0.363 | 0.44 % | n/a | 0.45 % | 1 (analogue I/O cells) |
| shared-clock/host-sum/12-bit | 2500 / 2500 / 2500 | 8/8 | 0/8 | 2.61 % | 21.15 % | 2.28 % | 0.198 | 2.86 % | 11.31 % | 0.24 % | 1 (analogue I/O cells) |
| fast-clock/host-sum/12-bit | 1000000 / 1000000 / 1000000 | 0/8 | 0/8 | 31.31 % | 96.27 % | 8.66 % | 0.910 | 1.08 % | inf % | 0.33 % | 1 (analogue I/O cells) |
| step-locked/ungated/12-bit | 32000 / 2000 / 16000 | 0/8 | 0/8 | 47.49 % | 223.80 % | 7.36 % | 1.162 | 0.72 % | 1.90 % | 0.35 % | 1 (analogue I/O cells) |

Thresholds: functional NRMSE <= 5 %; biological charge, shape, summation and tau <= 5 %, gate error <= 0.05 of the open-gate NMDA charge.

## Codes

| Design | Branch | f_clk (Hz) | SYS/CAB div | Cin | Cint | Cout | step decay (engine / codes) | violations |
|---|---|---|---|---|---|---|---|---|
| step-locked/host-sum/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/12-bit | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/host-sum/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/host-sum/12-bit/synced | ampa | 8000.0 | 4/500 | 17 | 237 | 6 | 0.818731 / 0.818722 | 0 |
| step-locked/host-sum/12-bit/synced | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/host-sum/12-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/analogue-sum/12-bit/synced | ampa | 8000.0 | 4/500 | 17 | 237 | 6 | 0.818731 / 0.818722 | 0 |
| step-locked/analogue-sum/12-bit/synced | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/analogue-sum/12-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/host-sum/16-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/16-bit | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/host-sum/16-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/host-sum/16-bit/synced | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/16-bit/synced | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/host-sum/16-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/analogue-sum/16-bit/synced | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/analogue-sum/16-bit/synced | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/analogue-sum/16-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/analogue-sum/12-16-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/analogue-sum/14-bit/synced | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/analogue-sum/14-bit/synced | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/analogue-sum/14-bit/synced | gaba | 8000.0 | 4/500 | 14 | 159 | 2 | 0.904837 / 0.904836 | 0 |
| step-locked/host-sum/8-10-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/host-sum/8-10-bit | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/host-sum/8-10-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| step-locked/analogue-sum/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/analogue-sum/12-bit | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/analogue-sum/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |
| shared-clock/host-sum/12-bit | ampa | 2500.0 | 16/400 | 59 | 252 | 21 | 0.818731 / 0.818643 | 0 |
| shared-clock/host-sum/12-bit | nmda | 2500.0 | 16/400 | 7 | 250 | 1 | 0.990050 / 0.990070 | 0 |
| shared-clock/host-sum/12-bit | gaba | 2500.0 | 16/400 | 72 | 245 | 10 | 0.904837 / 0.904825 | 0 |
| fast-clock/host-sum/12-bit | ampa | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.818731 / 0.019963 | 1 |
| fast-clock/host-sum/12-bit | nmda | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.990050 / 0.019963 | 1 |
| fast-clock/host-sum/12-bit | gaba | 1000000.0 | 1/16 | 1 | 255 | 1 | 0.904837 / 0.019963 | 1 |
| step-locked/ungated/12-bit | ampa | 32000.0 | 1/500 | 3 | 160 | 1 | 0.818731 / 0.819240 | 0 |
| step-locked/ungated/12-bit | nmda | 2000.0 | 16/500 | 7 | 200 | 1 | 0.990050 / 0.990075 | 0 |
| step-locked/ungated/12-bit | gaba | 16000.0 | 2/500 | 7 | 160 | 1 | 0.904837 / 0.905119 | 0 |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED)
- 12-, 14- and 16-bit converters are ASSUMED external parts; the 8-bit input uses the chip's LUT path (measured gain within 0.9 %), the 10-bit ADC is ASSUMED (MCP3008 class)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise
- branch outputs read by the host at the end of each engine step (one step of pipeline latency)
- SumInv is not in any decoded public design (analogue-sum designs are ASSUMED layouts)
