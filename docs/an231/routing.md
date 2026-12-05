# AN231E04 routing and CAM decode

What is known about the AN231E04's configuration memory beyond the sine oscillator, how
it is known, and how sure it is. The code is `crates/aarnn-an231/src/routing.rs`; the
tests in `crates/aarnn-an231/tests/routing_designs.rs` check every claim against the
public designs. The format of a configuration stream is in [README.md](README.md).

Confidence levels:

- **Hardware**: measured on the Pi.Ka (crowpi2).
- **Vendor**: stated by vendor-generated code or documentation for this chip, and
  consistent with every public design.
- **Inferred**: consistent with every public design that varies it, not measured.
- **Hypothesis**: fits the few designs that vary it, with alternatives open.

## Sources

| Source | Licence | Used for |
| --- | --- | --- |
| Okika pikapy: `4osc`, `4osc_dig`, `4osc_comp`, `4osc_sq`, `4osc_sawsq` (`.ahf`, four chips each), github.com/okikajre/pikapy | MIT-0 | sine oscillator, comparator, TriSqr/SawSqr oscillators, IO5 modes |
| Okika FPAASonar (commit 59c639e): `ApiCode.c` primaries for five channel states, `CAMCode.c`, `40k.csv`, `schematic.JPG`, github.com/OkikaTechnologies/FPAASonar | MIT | capacitor addresses of every CAM, clock tables, comparator words, LUT, the parameter-to-capacitor algorithms of FilterBilinear, GainInv, FilterBiquad and PeriodicWave |
| fpaa-tools (github.com/bshepp/fpaa-tools) | MIT-0 | nothing new (its only configuration is `4osc`) |
| anadigm-fpaa-automation | MIT | the list of the 49 CAMs an AN231E04 can host and their options (`reference/CAM_CATALOG.md`); no configuration data |
| Anadigm UM000231-U001, DS231000-U001 | vendor documentation | bank map, CAB contents (two op-amps, a comparator, capacitor banks, routing), IO cell types |

Excluded: three GitHub repositories with AnadigmDesigner2 files but no licence
(Imagine-Analog, Scanalog-Implementation, timequantum-anadigm). No vendor binary was
decompiled, and the encrypted `.ad2`/`.okt` design files were not read.

The sonar's five primaries are vendored as `tests/data/okika_sonar_fpaa{1..5}.ahf`
(the generated C arrays, framed with five leading nulls and a closing null like Okika's
exports) and its waveform as `okika_sonar_40k.csv`. Each is one configuration of a
single chip for one ultrasound channel:

| State | Input | Output | CAB1 | CAB2 | CAB3 | CAB4 |
| --- | --- | --- | --- | --- | --- | --- |
| FPAA1 | IO2 | IO1 | GainInv (15) + PeriodicWave + Comparator | FilterBiquad | FilterBiquad | GainInv (0.6) + FilterBilinear + Comparator |
| FPAA2 | IO3 | IO2 | as FPAA1 | | | |
| FPAA3 | IO4 | IO3 | GainInv (0.6) + FilterBilinear + Comparator | FilterBiquad | FilterBiquad | GainInv (15) + PeriodicWave + Comparator |
| FPAA4 | IO1 | IO4 | as FPAA1 | | | |
| FPAA5 | IO7 | IO6 | as FPAA1 | | | |

The receive chain is IO input, GainInv, FilterBilinear (40 kHz low pass), two band-pass
biquads, then a comparator against a GainInv-scaled level. FPAA3 swaps the CAMs of CAB1
and CAB4, which is what separates a CAB's own bytes from its input selects.

## Bank 00: clocks and power

The generated `ot_FPAAn_Clocks` table lists the clock fields in the same order as bank 00
bytes 0-11, and its values match the primary bytes of all five sonar states.

| Byte | Content | Confidence |
| --- | --- | --- |
| 0, 2 | Clock5, Clock4 delay periods | Vendor (always 0) |
| 1, 3, 4, 5, 6, 7 | Clock5, Clock4, Clock3, Clock2, Clock1, Clock0 divider: divisor = 2 x code, 0 = 1 | Vendor; Clock0 Hardware (README); code 0 = /1 from the sonar table (Clock1 = 1) and `4osc_sq` chip 3 |
| 8 | power-ups: bit 0 master, bits 2-5 Clock0-Clock3 | bits 0, 2 Hardware; bits 3-5 Inferred (`4osc_sq` 0D runs a CAB on Clock1, `4osc_dig` 25 outputs Clock3, the sonar's 1D runs Clock2) |
| 9 | SYS1 prescaler, ACLK / (2 x code), 0 = none | Hardware (README) |
| 10 | SYS2 prescaler | Vendor (always 0) |
| 11 | which clocks use SYS2 | 0x40 in every design, all of which run every clock from SYS1; encoding unknown |
| 12-16 | unknown: 00 00 51 FF, then 0F (most), 1F (`4osc`), 8F (`4osc_comp`) | unknown |
| 17 | power: 0x80, +0x01 analogue cells, +0x70 VMR, +0x02 watchdog (F1 everywhere) | Vendor (`GetApexSleepData`) |

With ACLK = 16 MHz the sonar runs Clock0 4 MHz (filters), Clock1 16 MHz, Clock2 2 MHz
(the LUT), Clock3 250 kHz. `routing::ChipClocks` decodes and rebuilds these bytes.

## CABs

Each CAB has bank A (03/05/07/09) and bank B (the next bank).

| Bytes | Content | Confidence |
| --- | --- | --- |
| A 0-7 | eight capacitor arrays, code = units | Vendor: every capacitor in the generated tables is in A 0-7; Hardware for the oscillator and comparator |
| B 0 bits 0-1 | CAB clock: 00 Clock0, 01 Clock1, 10 Clock2 | Inferred: `4osc_sq` chip 3 (0D) runs at 16 MHz where chips 0-2 (0C) run at 4 MHz (the frequency constant agrees only then), and the sonar's LUT CAB (CE) samples at 2 MHz (50 samples per 40 kHz period). The other bits are fixed per layout (0C, or CC with the LUT) |
| B 9-11 | op-amp/comparator control word; generated masks: hysteresis 0x40, polarity 0x18 of byte 9 | Vendor for position and masks; values 03 01 00 (oscillator, no comparator), 07 01 00 (comparator, signal ground), 27 01 00 (dual-input comparator), 3B 01 00 (TriSqr) |
| A 8-31, B 1-31 otherwise | switch settings, in four-byte groups such as `01 12 01 82` | not decoded; reproduced as layout templates |

### Layouts

The switch bytes of a CAB depend on the CAMs it holds, and every public design uses one of
eight combinations. `routing::CabLayout` keeps each as a template; `CabConfig::identify`
matches a CAB against them (every fixed byte, including whether the stream wrote it), and
`CabConfig::image` rebuilds it. All 44 non-empty CABs of the ten designs match a layout and
rebuild byte for byte.

| Layout | Seen in | Variable bytes |
| --- | --- | --- |
| OscillatorSine | `4osc` CAB1, `4osc_comp` CAB4 | caps |
| Comparator | `4osc_comp` CAB1 | caps 0-1, input A17 |
| SawSqComparator | `4osc_sawsq` CAB1 | caps 0-1, A17 |
| OscillatorSawSqr | `4osc_sawsq` CAB4 | caps, A17 |
| OscillatorTriSqr | `4osc_sq` CAB1 | caps, clock |
| FilterBiquad | sonar CAB2, CAB3 | caps, input A25 |
| GainBilinearComparator | sonar FPAA1 CAB4, FPAA3 CAB1 | caps, filter input B6, comparator input B29 |
| GainWaveComparator | sonar FPAA1 CAB1, FPAA3 CAB4 | caps, gain input A25 + B17, B1-B8 (vary with the IO channel) |

Layouts relocate: Okika moved the oscillator from CAB1 to CAB4 with every byte equal, and
the sonar's CAB1/CAB4 swap changes only the input selects (Inferred, both from public
designs; `layouts_relocate_between_cabs`).

### Input selects

An input select is a byte of the form `1N` (or `N0`) whose nibble N names the source. Codes
seen, by layout and destination CAB:

| Layout, input | In CAB | Code | Source | Seen in |
| --- | --- | --- | --- | --- |
| FilterBiquad (A25) | 2 | F | CAB4 | sonar FPAA1/2/4/5 |
| FilterBiquad (A25) | 2 | B | CAB1 | sonar FPAA3 |
| FilterBiquad (A25) | 3 | 8 | CAB2 | all sonar states |
| Comparator (A17) | 1 | C | CAB4 (oscillator) | `4osc_comp` |
| GainBilinearComparator, comparator (B29) | 4 | A | CAB3 | sonar FPAA1/2/4/5 |
| GainBilinearComparator, comparator (B29) | 1 | C | CAB3 | sonar FPAA3 |
| GainBilinearComparator, filter (B6, whole byte) | 4 | 08 | CAB1 | sonar FPAA1/2/4/5 |
| GainBilinearComparator, filter (B6, whole byte) | 1 | 20 | CAB4 | sonar FPAA3 |
| GainWaveComparator, gain (A25 high, B17 low) | 1 | 9 | IO line (IO2 or IO1) | sonar FPAA1, FPAA4 |
| GainWaveComparator, gain | 1 | 7 | IO line (IO3 or IO7) | sonar FPAA2, FPAA5 |
| GainWaveComparator, gain | 4 | F | IO line (IO4) | sonar FPAA3 |

Confidence: Inferred for the biquad and comparator rows (each code follows its source when
the sonar moves it); Hypothesis for B6 (the only other byte that changes in the swap).
Codes depend on the destination and on the input port (CAB1 reads CAB4 as C at A17 and CAB3
as C at B29), so there is no general formula yet. `CabConfig::set_input` accepts only the
pairs in this table. An external input shares one CAB-side code between two IO cells; bank
02 completes the path.

### CAM models

From the generated `CAMCode.c`. Each reproduces the sonar's codes or stated parameters
(`sonar_filters_reproduce_their_design`, `periodic_wave_rebuilds_the_sonar_lut`).

**FilterBilinear (low pass)**, capacitors Cin = A7, Cint = A5, Cout = A6 in the
GainBilinearComparator layout:

```
H(z) = (Cin/2)(1 + z^-1) / ((Cint + Cout) - Cint z^-1)
     = bilinear transform of G / (1 + s tau)
G = Cin / Cout
tau = (2 Cint + Cout) / (2 Cout f_clk)           (prototype time constant)
f_corner = f_clk / pi * atan(Cout / (2 Cint + Cout))
```

This is a switched-capacitor integrator Cint with a damping switched capacitor Cout,
equivalent to an inverting RC low pass with R_f = 1/(f_clk Cout), C_f = Cint and
R_in = 1/(f_clk Cin) (tau = R_f C_f plus half a clock period). The vendor synthesis
(`BilinearFilter::synthesize`) gives (12, 185, 12) for 40 kHz, gain 1 at 4 MHz, the sonar's
codes. Confidence: Vendor for the formula and the capacitor bytes; the response has not been
measured on hardware (see below). At the largest ratio (Cint 255, Cout 1) tau is about
255 / f_clk and the corner about f_clk / 1600, so AARNN's 5-100 ms synaptic time constants
need CAB clocks of about 2.5-51 kHz, and 0.2-2 s homeostatic leaks 0.13-1.3 kHz, inside the
61 Hz-8 MHz the prescaler and Clock0 reach.

**GainInv**: G = Cin / Cout with Cin = A3 = A4 and Cout = A1 = A2 (Vendor). The vendor
ratio search gives the sonar's 255/17 (15) and 153/255 (0.6).

**FilterBiquad, band pass** (type I): CB = A0 + A1, C4 = A2, C3 = A3, Cp = A4,
CA = A5 + A6, C2 = A7 (Vendor):

```
w0 T = sqrt(C2 C3 / (CA CB)),  f0 = f_clk / pi * asin(w0 T / 2)
Q = CB w0 T / C4,  G = Cp / C4
```

The sonar's codes give 40.9 kHz, Q 0.69, gain 10 (designed 40 kHz, Q 0.707). The vendor
synthesis does not reproduce them exactly (AnadigmDesigner2's "automatic" topology choice
may differ).

**PeriodicWave**: a 256-sample LUT (banks 10-17) played at the CAB clock, scaled by one
capacitor (A5 in the GainWaveComparator layout): `Cout = AdjustCap(254 / max|v|)`,
`lut[i] = AdjustCap(128 + v[i] Cout / 2)`. From `40k.csv` this rebuilds the sonar's LUT
and its Cout of 0x55 exactly (Vendor). The counter roll-over is bank 01 byte 20 (Vendor).

**OscillatorTriSqr** (square/triangle relaxation oscillator: an integrator and a comparator
with hysteresis): across `4osc_sq`'s four chips the measured frequency is
f_clk (A6 + A7) / (A4 + A5) times 0.141-0.160 (Inferred); see the hardware section.

The sine oscillator and the comparator threshold are in [README.md](README.md).

## IO cells

| Item | Content | Confidence |
| --- | --- | --- |
| Bank 02 byte 22 | IO5 mode: 08 analogue bypass out (`4osc`, `4osc_sq`, `4osc_sawsq`), 50 digital out (`4osc_dig`, `4osc_comp`), A0 in the sonar (IO5P = trigger input) | Inferred |
| Bank 01 byte 14, low nibble | IO5P digital source | Hypothesis, see hardware |
| Bank 01 byte 13, low nibble | IO5N digital source | Hypothesis, see hardware |
| Source codes | 1-4 comparator of CAB1-4 (1 seen), A-F Clock0-Clock5 (A, D seen); the manual lists the six clocks, comparator/ADC outputs and a transfer-done flag | Hypothesis; A = Clock0 and D = Clock3 fit `4osc_dig`'s measured 80-454 kHz and 245 kHz |
| Bank 01 bytes 13-14, high nibbles | E/A and A in every design | unknown |
| Bank 02 bytes 9-20 | IO4, IO3, IO2, IO1 in three-byte slots (9-11, 12-14, 15-17, 18-20): `56 03` the sonar's output cell, `00 40` its input cell (bypass), `00 08` the unused ones, `46 03` IO1-3 in the IO6/IO7 state; byte 20 is 08 in every state | Hypothesis (slot order from the five channel states) |
| Bank 02 bytes 0-8 | IO-to-CAB connections: one or two non-zero bytes per sonar state (C1 at byte 7 or 1, 50/05 at byte 3 or 2, 0C/10 at byte 7), 80 or 50 at byte 6 for a CAB1 output on IO5 | not decoded |
| Bank 01 bytes 2, 5, 7, 11, 12, 16-19, 21-22, 30-31 | LUT/counter and IO control: 30-31 are 02 FF everywhere; bytes 2 and 16 change when the LUT CAM moves from CAB1 to CAB4 (24/21, 03/09); bytes 11-12 when the input moves to IO7 | not decoded |

`routing::Io5Output` reads and writes the IO5 selection. Everything else in banks 01-02 is
carried as opaque bytes (`ChipDecode::opaque`): 418 of the 3734 bytes the ten designs write,
with bank 00 bytes 12-16.

## Hardware checks (crowpi2, 5 Dec 2026)

Pending.

## What is still unknown

- The meaning of the switch bytes inside a layout. New CAM combinations (SumFilter,
  Integrator, Multiplier, Hold, DelayLine and others) cannot be built until a public design
  shows them or the four-byte switch groups are understood.
- A general input-select formula. Only the eleven (layout, destination, source) pairs above
  are known.
- The IO routing in bank 02 bytes 0-8 and most of bank 01, so an external input or an
  analogue output cannot be routed to a new place.
- Bank 00 bytes 11-16.
- On the Pi.Ka, a kernel has no analogue input (the Pi only reads IO5P/IO5N), so any
  hardware kernel must take its input from an on-chip source (the LUT through
  PeriodicWave, an oscillator, or a reference changed by reconfiguration), and its output
  must reach IO5 through a comparator in CAB1 (the only comparator-to-IO5 code seen).

## Next experiments

1. **Bilinear filter response through a comparator.** Start from the sonar's FPAA3 layout
   (FilterBilinear and the dual-input comparator in CAB1, band passes in CAB2-3) with the
   oscillator in CAB4 instead of the GainInv/PeriodicWave CAB (the filter reads CAB4 there),
   IO5P = comparator 1 (`A1`, from `4osc_comp`). Sweeping the oscillator and measuring the
   comparator duty gives the chain's magnitude response; sweeping Cint gives the filter's
   corner. Every byte is from a public design, but the combination is new and has to be
   approached one byte at a time from `4osc_comp`.
2. **Comparator sources.** Point IO5P at comparators 2-4 (codes 2-4 are unseen) only after
   a public design shows them.
3. **More public designs**, particularly any exported `.ahf` with SumFilter, Integrator or
   Multiplier CAMs under a clear licence.
