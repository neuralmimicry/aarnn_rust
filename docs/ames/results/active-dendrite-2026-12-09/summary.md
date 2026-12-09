# Active-dendrite kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_active_dendritic_compartment` at dt = 1 ms, calcium tau 120 ms, plateau tau 350 ms, influx 0.1, threshold 1, plateau gain 0.4, branching gain 1. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | Boost NRMSE max | Curve | Onset | Leak | Ca tau | Plateau tau | Gain | Plateau noise | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-trigger/12-bit | 2000 | 8/8 | 8/8 | 1.24 % | 0.036 | 0.52 % | 0.000 | 0.48 % | 0.00 % | 0.026 | 0.014 | 3 (analogue I/O cells) | 0 |
| host-trigger/12-bit/ca-input | 2000 | 8/8 | 8/8 | 1.24 % | 0.036 | 0.52 % | 0.000 | 0.48 % | 0.00 % | 0.026 | 0.014 | 3 (analogue I/O cells) | 0 |
| host-trigger/12-bit/synced | 1000 | 8/8 | 8/8 | 1.24 % | 0.036 | 0.35 % | 0.000 | 0.25 % | 0.00 % | 0.014 | 0.014 | 3 (analogue I/O cells) | 0 |
| host-trigger/12-bit/synced/ca-input | 1000 | 8/8 | 8/8 | 0.22 % | 0.006 | 0.35 % | 0.000 | 0.30 % | 0.00 % | 0.002 | 0.002 | 3 (analogue I/O cells) | 0 |
| host-trigger/16-bit/synced | 1000 | 8/8 | 8/8 | 1.24 % | 0.036 | 0.21 % | 0.000 | 0.16 % | 0.00 % | 0.014 | 0.014 | 3 (analogue I/O cells) | 0 |
| host-trigger/16-bit/synced/ca-input | 1000 | 8/8 | 8/8 | 1.25 % | 0.036 | 0.21 % | 0.000 | 0.15 % | 0.00 % | 0.025 | 0.014 | 3 (analogue I/O cells) | 0 |
| lut-trigger/12-bit/synced | 500 / 500 | 8/8 | 8/8 | 1.15 % | 0.033 | 0.52 % | 0.001 | n/a | 0.50 % | 0.013 | 0.014 | 1 (the chip's one LUT) | 0 |
| lut-trigger/12-bit/synced/ca-input | 2000 / 500 | 8/8 | 8/8 | 1.26 % | 0.033 | 0.86 % | 0.001 | n/a | 0.42 % | 0.025 | 0.014 | 1 (the chip's one LUT) | 0 |
| lut-trigger/16-bit/synced | 500 / 500 | 8/8 | 8/8 | 1.14 % | 0.033 | 0.60 % | 0.000 | n/a | 0.34 % | 0.013 | 0.014 | 1 (the chip's one LUT) | 0 |
| lut-trigger/16-bit/synced/ca-input | 500 / 500 | 8/8 | 8/8 | 1.33 % | 0.033 | 0.44 % | 0.000 | n/a | 0.34 % | 0.023 | 0.014 | 1 (the chip's one LUT) | 0 |
| comparator/k1 | 2000 | 0/8 | 0/8 | 68.48 % | 0.829 | 9.15 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k1/ca-input | 2000 | 0/8 | 0/8 | 68.48 % | 0.829 | 9.15 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k4 | 2000 | 0/8 | 0/8 | 68.50 % | 0.829 | 9.13 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k4/ca-input | 2000 | 0/8 | 0/8 | 68.50 % | 0.829 | 9.13 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k16 | 2000 | 0/8 | 0/8 | 68.50 % | 0.829 | 9.13 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k16/ca-input | 2000 | 0/8 | 0/8 | 68.50 % | 0.829 | 9.13 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k16/synced | 1000 | 0/8 | 0/8 | 68.21 % | 0.829 | 8.96 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k16/synced/ca-input | 1000 | 0/8 | 0/8 | 68.43 % | 0.829 | 9.07 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| dither/k1 | 2000 / wave 1000000 | 8/8 | 7/8 | 1.82 % | 0.052 | 2.40 % | 0.000 | n/a | 0.00 % | 0.029 | 0.021 | 2 (IO5 lines to the Pi) | 0 |
| dither/k1/ca-input | 2000 / wave 1000000 | 8/8 | 7/8 | 1.82 % | 0.052 | 2.40 % | 0.000 | n/a | 0.00 % | 0.029 | 0.021 | 2 (IO5 lines to the Pi) | 0 |
| dither/k4 | 2000 / wave 250000 | 8/8 | 8/8 | 1.40 % | 0.043 | 1.36 % | 0.000 | n/a | 0.00 % | 0.027 | 0.016 | 2 (IO5 lines to the Pi) | 0 |
| dither/k4/ca-input | 2000 / wave 250000 | 8/8 | 8/8 | 1.40 % | 0.043 | 1.36 % | 0.000 | n/a | 0.00 % | 0.027 | 0.016 | 2 (IO5 lines to the Pi) | 0 |
| dither/k16 | 2000 / wave 250000 | 8/8 | 8/8 | 1.31 % | 0.039 | 0.90 % | 0.000 | n/a | 0.00 % | 0.026 | 0.015 | 2 (IO5 lines to the Pi) | 0 |
| dither/k16/ca-input | 2000 / wave 250000 | 8/8 | 8/8 | 1.31 % | 0.039 | 0.90 % | 0.000 | n/a | 0.00 % | 0.026 | 0.015 | 2 (IO5 lines to the Pi) | 0 |
| dither/k16/synced | 1000 / wave 250000 | 8/8 | 8/8 | 1.35 % | 0.039 | 0.88 % | 0.000 | n/a | 0.00 % | 0.017 | 0.016 | 2 (IO5 lines to the Pi) | 0 |
| dither/k16/synced/ca-input | 2000 / wave 250000 | 8/8 | 8/8 | 1.31 % | 0.039 | 1.52 % | 0.000 | n/a | 0.00 % | 0.026 | 0.015 | 2 (IO5 lines to the Pi) | 0 |

Thresholds: functional boost NRMSE <= 5 %; biological plateau curve <= 0.05, onset <= 5 %, leak below threshold <= 0.05, calcium and plateau tau <= 5 %, gain <= 0.05. A design with a violation passes nothing.

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | other |
|---|---|---|---|---|---|---|---|---|---|---|
| host-trigger/12-bit | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39 |
| host-trigger/12-bit/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39 |
| host-trigger/12-bit/synced | calcium | 1000.0 | 32/500 | 1 | 3 | 239 | 2 | 0.991701 / 0.991701 | 1.5 | calcium rail 8.38 |
| host-trigger/12-bit/synced/ca-input | calcium | 1000.0 | 32/500 | 1 | 2 | 239 | 2 | 0.991701 / 0.991701 | 1.5 | calcium rail 12.57 |
| host-trigger/16-bit/synced | calcium | 1000.0 | 32/500 | 1 | 3 | 239 | 2 | 0.991701 / 0.991701 | 1.5 | calcium rail 8.38 |
| host-trigger/16-bit/synced/ca-input | calcium | 1000.0 | 32/500 | 1 | 2 | 239 | 2 | 0.991701 / 0.991701 | 1 | calcium rail 8.38 |
| lut-trigger/12-bit/synced | calcium | 500.0 | 64/500 | 2 | 6 | 238 | 4 | 0.991701 / 0.991701 | 1.5 | calcium rail 8.41 |
| lut-trigger/12-bit/synced | plateau | 500.0 | 64/500 | 2 | 1 | 175 | 1 | 0.997147 / 0.997155 | 1.5 |  |
| lut-trigger/12-bit/synced/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39 |
| lut-trigger/12-bit/synced/ca-input | plateau | 500.0 | 64/500 | 2 | 1 | 175 | 1 | 0.997147 / 0.997155 | 1 |  |
| lut-trigger/16-bit/synced | calcium | 500.0 | 64/500 | 2 | 6 | 238 | 4 | 0.991701 / 0.991701 | 1.5 | calcium rail 8.41 |
| lut-trigger/16-bit/synced | plateau | 500.0 | 64/500 | 2 | 1 | 175 | 1 | 0.997147 / 0.997155 | 1.5 |  |
| lut-trigger/16-bit/synced/ca-input | calcium | 500.0 | 64/500 | 2 | 4 | 238 | 4 | 0.991701 / 0.991701 | 1 | calcium rail 8.41 |
| lut-trigger/16-bit/synced/ca-input | plateau | 500.0 | 64/500 | 2 | 1 | 175 | 1 | 0.997147 / 0.997155 | 1 |  |
| comparator/k1 | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1.5 | calcium rail 12.59; threshold 0.0794 of full scale |
| comparator/k1/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1.5 | calcium rail 12.59; threshold 0.0794 of full scale |
| comparator/k4 | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1.5 | calcium rail 12.59; threshold 0.0794 of full scale |
| comparator/k4/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1.5 | calcium rail 12.59; threshold 0.0794 of full scale |
| comparator/k16 | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1.5 | calcium rail 12.59; threshold 0.0794 of full scale |
| comparator/k16/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1.5 | calcium rail 12.59; threshold 0.0794 of full scale |
| comparator/k16/synced | calcium | 1000.0 | 32/500 | 1 | 3 | 239 | 2 | 0.991701 / 0.991701 | 1.5 | calcium rail 8.38; threshold 0.1194 of full scale |
| comparator/k16/synced/ca-input | calcium | 1000.0 | 32/500 | 1 | 2 | 239 | 2 | 0.991701 / 0.991701 | 1.5 | calcium rail 12.57; threshold 0.0796 of full scale |
| dither/k1 | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 1 reads per step |
| dither/k1/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 1 reads per step |
| dither/k4 | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 4 reads per step |
| dither/k4/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 4 reads per step |
| dither/k16 | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 16 reads per step |
| dither/k16/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 16 reads per step |
| dither/k16/synced | calcium | 1000.0 | 32/500 | 1 | 3 | 239 | 2 | 0.991701 / 0.991701 | 1.5 | calcium rail 8.38; wave from 0.1194 of full scale, 16 reads per step |
| dither/k16/synced/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 240 | 1 | 0.991701 / 0.991718 | 1 | calcium rail 8.39; wave from 0.1191 of full scale, 16 reads per step |

## Violations

None.

## Parts

| Design | Decoded or measured | ASSUMED |
|---|---|---|
| host-trigger/12-bit | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); free-running host writes (25 us measured latency) | 12-bit external input DAC; 12-bit external ADC on the calcium output (the Pi.Ka has no ADC path) |
| host-trigger/12-bit/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); free-running host writes (25 us measured latency) | 12-bit external input DAC; 12-bit external ADC on the calcium output (the Pi.Ka has no ADC path) |
| host-trigger/12-bit/synced | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 12-bit external input DAC; 12-bit external ADC on the calcium output (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clock |
| host-trigger/12-bit/synced/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 12-bit external input DAC; 12-bit external ADC on the calcium output (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clock |
| host-trigger/16-bit/synced | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 16-bit external input DAC; 16-bit external ADC on the calcium output (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clock |
| host-trigger/16-bit/synced/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 16-bit external input DAC; 16-bit external ADC on the calcium output (the Pi.Ka has no ADC path); host writes phase-locked to the CAB clock |
| lut-trigger/12-bit/synced | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 12-bit external input DAC; TransferFunction (8-bit SAR + LUT) on the calcium output: not decoded; plateau FilterBilinear fed from the LUT: routing not decoded; 12-bit external ADC on the plateau output; host writes phase-locked to the CAB clock |
| lut-trigger/12-bit/synced/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 12-bit external input DAC; TransferFunction (8-bit SAR + LUT) on the calcium output: not decoded; plateau FilterBilinear fed from the LUT: routing not decoded; 12-bit external ADC on the plateau output; host writes phase-locked to the CAB clock |
| lut-trigger/16-bit/synced | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 16-bit external input DAC; TransferFunction (8-bit SAR + LUT) on the calcium output: not decoded; plateau FilterBilinear fed from the LUT: routing not decoded; 16-bit external ADC on the plateau output; host writes phase-locked to the CAB clock |
| lut-trigger/16-bit/synced/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s) | 16-bit external input DAC; TransferFunction (8-bit SAR + LUT) on the calcium output: not decoded; plateau FilterBilinear fed from the LUT: routing not decoded; 16-bit external ADC on the plateau output; host writes phase-locked to the CAB clock |
| comparator/k1 | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded); free-running host writes (25 us measured latency) |  |
| comparator/k1/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded); free-running host writes (25 us measured latency) |  |
| comparator/k4 | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded); free-running host writes (25 us measured latency) |  |
| comparator/k4/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded); free-running host writes (25 us measured latency) |  |
| comparator/k16 | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded); free-running host writes (25 us measured latency) |  |
| comparator/k16/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded); free-running host writes (25 us measured latency) |  |
| comparator/k16/synced | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded) | host writes phase-locked to the CAB clock |
| comparator/k16/synced/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); 8-bit LUT input path into the filter (measured, gain within 0.9 %); IO5 digital line to the Pi (measured: rhythm slots); comparator after the FilterBilinear (GainBilinearComparator layout, decoded) | host writes phase-locked to the CAB clock |
| dither/k1 | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots); free-running host writes (25 us measured latency) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded |
| dither/k1/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots); free-running host writes (25 us measured latency) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded |
| dither/k4 | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots); free-running host writes (25 us measured latency) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded |
| dither/k4/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots); free-running host writes (25 us measured latency) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded |
| dither/k16 | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots); free-running host writes (25 us measured latency) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded |
| dither/k16/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots); free-running host writes (25 us measured latency) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded |
| dither/k16/synced | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded; host writes phase-locked to the CAB clock |
| dither/k16/synced/ca-input | FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s); IO5 digital line to the Pi (measured: rhythm slots) | 12-bit external input DAC; PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded; host writes phase-locked to the CAB clock |

## Assumptions

- host write latency 25 us (MEASURED, pika serve on crowpi2); jitter 20 us 1-sigma (ASSUMED), also on each comparator read
- 12- and 16-bit converters are ASSUMED external parts; the comparator class's 8-bit input is the chip's LUT path (measured gain within 0.9 %)
- capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), comparator offset 0.78 mV 1-sigma, 300 nV/rtHz noise
- the host reads calcium or plateau at the end of each step, or samples the comparator line during it (one step of pipeline latency)
- TransferFunction, the LUT-to-section routing and a comparator against a waveform are in no decoded design (lut-trigger and dither are ASSUMED layouts)
