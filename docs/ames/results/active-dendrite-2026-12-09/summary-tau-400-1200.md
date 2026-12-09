# Active-dendrite kernel on the AN231E04 (SIMULATED)

Reference: the Runner's `apply_active_dendritic_compartment` at dt = 1 ms, calcium tau 400 ms, plateau tau 1200 ms, influx 0.1, threshold 1, plateau gain 0.4, branching gain 1. Device: Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path). Held-out verdicts over 8 device instances.

| Design | Clocks (Hz) | Functional | Biological | Boost NRMSE max | Curve | Onset | Leak | Ca tau | Plateau tau | Gain | Plateau noise | Per chip | Violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| host-trigger/12-bit | 2000 | 0/8 | 0/8 | 46.92 % | 0.533 | 100.00 % | 0.000 | 68.14 % | 0.00 % | 0.240 | 0.308 | 3 (analogue I/O cells) | 1 |
| host-trigger/12-bit/ca-input | 2000 | 0/8 | 0/8 | 46.92 % | 0.532 | 100.00 % | 0.000 | 68.12 % | 0.00 % | 0.240 | 0.307 | 3 (analogue I/O cells) | 1 |
| host-trigger/12-bit/synced | 250 | 8/8 | 8/8 | 1.22 % | 0.035 | 0.68 % | 0.000 | 0.24 % | 0.00 % | 0.014 | 0.014 | 3 (analogue I/O cells) | 0 |
| host-trigger/12-bit/synced/ca-input | 500 | 8/8 | 8/8 | 0.45 % | 0.009 | 0.68 % | 0.000 | 0.55 % | 0.00 % | 0.004 | 0.004 | 3 (analogue I/O cells) | 0 |
| host-trigger/16-bit/synced | 250 | 8/8 | 8/8 | 0.38 % | 0.005 | 0.56 % | 0.000 | 0.15 % | 0.00 % | 0.002 | 0.002 | 3 (analogue I/O cells) | 0 |
| host-trigger/16-bit/synced/ca-input | 250 | 8/8 | 8/8 | 1.82 % | 0.036 | 0.56 % | 0.000 | 0.14 % | 0.00 % | 0.014 | 0.014 | 3 (analogue I/O cells) | 0 |
| lut-trigger/12-bit/synced | 250 / 500 | 0/8 | 0/8 | 26.44 % | 0.545 | 3.89 % | 0.001 | n/a | 57.49 % | 0.218 | 0.343 | 1 (the chip's one LUT) | 1 |
| lut-trigger/12-bit/synced/ca-input | 250 / 500 | 0/8 | 0/8 | 26.42 % | 0.528 | 6.49 % | 0.001 | n/a | 57.48 % | 0.211 | 0.339 | 1 (the chip's one LUT) | 1 |
| lut-trigger/16-bit/synced | 250 / 500 | 0/8 | 0/8 | 26.43 % | 0.545 | 3.85 % | 0.000 | n/a | 57.39 % | 0.218 | 0.342 | 1 (the chip's one LUT) | 1 |
| lut-trigger/16-bit/synced/ca-input | 250 / 500 | 0/8 | 0/8 | 26.43 % | 0.528 | 6.26 % | 0.000 | n/a | 57.38 % | 0.211 | 0.339 | 1 (the chip's one LUT) | 1 |
| comparator/k1 | 2000 | 0/8 | 0/8 | 46.92 % | 0.498 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.226 | 1 (the chip's one LUT) | 1 |
| comparator/k1/ca-input | 2000 | 0/8 | 0/8 | 46.92 % | 0.498 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.226 | 1 (the chip's one LUT) | 1 |
| comparator/k4 | 2000 | 0/8 | 0/8 | 46.92 % | 0.498 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.226 | 1 (the chip's one LUT) | 1 |
| comparator/k4/ca-input | 2000 | 0/8 | 0/8 | 46.92 % | 0.498 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.226 | 1 (the chip's one LUT) | 1 |
| comparator/k16 | 2000 | 0/8 | 0/8 | 46.92 % | 0.498 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.226 | 1 (the chip's one LUT) | 1 |
| comparator/k16/ca-input | 2000 | 0/8 | 0/8 | 46.92 % | 0.498 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.226 | 1 (the chip's one LUT) | 1 |
| comparator/k16/synced | 250 | 0/8 | 0/8 | 65.88 % | 0.829 | 8.98 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| comparator/k16/synced/ca-input | 500 | 0/8 | 0/8 | 65.93 % | 0.829 | 9.10 % | 0.000 | n/a | 0.00 % | 0.332 | 0.383 | 1 (the chip's one LUT) | 0 |
| dither/k1 | 2000 / wave 1000000 | 0/8 | 0/8 | 46.92 % | 0.538 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.309 | 2 (IO5 lines to the Pi) | 1 |
| dither/k1/ca-input | 2000 / wave 1000000 | 0/8 | 0/8 | 46.92 % | 0.532 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.307 | 2 (IO5 lines to the Pi) | 1 |
| dither/k4 | 2000 / wave 1000000 | 0/8 | 0/8 | 46.92 % | 0.543 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.310 | 2 (IO5 lines to the Pi) | 1 |
| dither/k4/ca-input | 2000 / wave 1000000 | 0/8 | 0/8 | 46.92 % | 0.535 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.308 | 2 (IO5 lines to the Pi) | 1 |
| dither/k16 | 2000 / wave 1000000 | 0/8 | 0/8 | 46.92 % | 0.541 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.309 | 2 (IO5 lines to the Pi) | 1 |
| dither/k16/ca-input | 2000 / wave 1000000 | 0/8 | 0/8 | 46.92 % | 0.533 | 100.00 % | 0.000 | n/a | 0.00 % | 0.240 | 0.308 | 2 (IO5 lines to the Pi) | 1 |
| dither/k16/synced | 250 / wave 4000000 | 8/8 | 8/8 | 1.20 % | 0.035 | 1.37 % | 0.000 | n/a | 0.00 % | 0.015 | 0.015 | 2 (IO5 lines to the Pi) | 0 |
| dither/k16/synced/ca-input | 500 / wave 4000000 | 8/8 | 8/8 | 2.02 % | 0.036 | 1.35 % | 0.000 | n/a | 0.00 % | 0.015 | 0.014 | 2 (IO5 lines to the Pi) | 0 |

Thresholds: functional boost NRMSE <= 5 %; biological plateau curve <= 0.05, onset <= 5 %, leak below threshold <= 0.05, calcium and plateau tau <= 5 %, gain <= 0.05. A design with a violation passes nothing.

## Codes

| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | other |
|---|---|---|---|---|---|---|---|---|---|---|
| host-trigger/12-bit | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00 |
| host-trigger/12-bit/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02 |
| host-trigger/12-bit/synced | calcium | 250.0 | 128/500 | 4 | 3 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 8.41 |
| host-trigger/12-bit/synced/ca-input | calcium | 500.0 | 64/500 | 2 | 1 | 200 | 1 | 0.997503 / 0.997509 | 1.5 | calcium rail 12.61 |
| host-trigger/16-bit/synced | calcium | 250.0 | 128/500 | 4 | 3 | 199 | 2 | 0.997503 / 0.997503 | 3 | calcium rail 16.82 |
| host-trigger/16-bit/synced/ca-input | calcium | 250.0 | 128/500 | 4 | 2 | 199 | 2 | 0.997503 / 0.997503 | 1 | calcium rail 8.41 |
| lut-trigger/12-bit/synced | calcium | 250.0 | 128/500 | 4 | 3 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 8.41 |
| lut-trigger/12-bit/synced | plateau | 500.0 | 64/500 | 2 | 1 | 255 | 1 | 0.999167 / 0.998045 | 1.5 |  |
| lut-trigger/12-bit/synced/ca-input | calcium | 250.0 | 128/500 | 4 | 2 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 12.61 |
| lut-trigger/12-bit/synced/ca-input | plateau | 500.0 | 64/500 | 2 | 1 | 255 | 1 | 0.999167 / 0.998045 | 1.5 |  |
| lut-trigger/16-bit/synced | calcium | 250.0 | 128/500 | 4 | 3 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 8.41 |
| lut-trigger/16-bit/synced | plateau | 500.0 | 64/500 | 2 | 1 | 255 | 1 | 0.999167 / 0.998045 | 1.5 |  |
| lut-trigger/16-bit/synced/ca-input | calcium | 250.0 | 128/500 | 4 | 2 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 12.61 |
| lut-trigger/16-bit/synced/ca-input | plateau | 500.0 | 64/500 | 2 | 1 | 255 | 1 | 0.999167 / 0.998045 | 1.5 |  |
| comparator/k1 | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00; threshold 0.1111 of full scale |
| comparator/k1/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02; threshold 0.2485 of full scale |
| comparator/k4 | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00; threshold 0.1111 of full scale |
| comparator/k4/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02; threshold 0.2485 of full scale |
| comparator/k16 | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00; threshold 0.1111 of full scale |
| comparator/k16/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02; threshold 0.2485 of full scale |
| comparator/k16/synced | calcium | 250.0 | 128/500 | 4 | 3 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 8.41; threshold 0.1189 of full scale |
| comparator/k16/synced/ca-input | calcium | 500.0 | 64/500 | 2 | 1 | 200 | 1 | 0.997503 / 0.997509 | 1.5 | calcium rail 12.61; threshold 0.0793 of full scale |
| dither/k1 | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00; wave from 0.1111 of full scale, 1 reads per step |
| dither/k1/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02; wave from 0.2485 of full scale, 1 reads per step |
| dither/k4 | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00; wave from 0.1111 of full scale, 4 reads per step |
| dither/k4/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02; wave from 0.2485 of full scale, 4 reads per step |
| dither/k16 | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 9.00; wave from 0.1111 of full scale, 16 reads per step |
| dither/k16/ca-input | calcium | 2000.0 | 16/500 | 1 | 1 | 255 | 1 | 0.997503 / 0.992203 | 1.5 | calcium rail 4.02; wave from 0.2485 of full scale, 16 reads per step |
| dither/k16/synced | calcium | 250.0 | 128/500 | 4 | 3 | 199 | 2 | 0.997503 / 0.997503 | 1.5 | calcium rail 8.41; wave from 0.1189 of full scale, 16 reads per step |
| dither/k16/synced/ca-input | calcium | 500.0 | 64/500 | 2 | 1 | 200 | 1 | 0.997503 / 0.997509 | 1 | calcium rail 8.41; wave from 0.1189 of full scale, 16 reads per step |

## Violations

- host-trigger/12-bit: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- host-trigger/12-bit/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- lut-trigger/12-bit/synced: plateau: per-clock pole 0.998335 needs a ratio outside 1/255..255
- lut-trigger/12-bit/synced/ca-input: plateau: per-clock pole 0.998335 needs a ratio outside 1/255..255
- lut-trigger/16-bit/synced: plateau: per-clock pole 0.998335 needs a ratio outside 1/255..255
- lut-trigger/16-bit/synced/ca-input: plateau: per-clock pole 0.998335 needs a ratio outside 1/255..255
- comparator/k1: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- comparator/k1/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- comparator/k4: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- comparator/k4/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- comparator/k16: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- comparator/k16/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- dither/k1: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- dither/k1/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- dither/k4: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- dither/k4/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- dither/k16: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255
- dither/k16/ca-input: calcium: per-clock pole 0.998751 needs a ratio outside 1/255..255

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
