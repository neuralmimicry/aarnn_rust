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
| B 0 bits 0-1 | CAB clock: 00 Clock0, 01 Clock1, 10 Clock2 | Hardware for 00/01: 0C -> 0D moved a TriSqr oscillator from 80.4 to 309.5 kHz and back (Clock1 = 4 x Clock0). 10 Inferred: the sonar's LUT CAB (CE) samples at 2 MHz (50 samples per 40 kHz period). The other bits are fixed per layout (0C, or CC with the LUT) |
| B 9-11 | op-amp/comparator control word; generated masks: hysteresis 0x40, polarity 0x18 of byte 9 | Vendor for position and masks; values 03 01 00 (oscillator, no comparator), 07 01 00 (comparator, signal ground), 27 01 00 (dual-input comparator), 3B 01 00 (TriSqr). Hardware: clearing byte 9 of a working comparator forced its output high |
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
| GainBilinearComparator, B6 | 4 | 10 | CAB1's LUT, to the comparator without the filter | crowpi2 7 Dec only |
| GainBilinearComparator, comparator (B29) | 4 | B | a DC-coupled node after the filter (unidentified) | crowpi2 7 Dec only |

Confidence: Inferred for the biquad and comparator rows (each code follows its source when
the sonar moves it); Hypothesis for B6 (the only other byte that changes in the swap), except
that FPAA1's 08 is Hardware since 7 Dec: it carries CAB1's PeriodicWave (LUT) output into the
filter (below). The two rows marked "crowpi2 7 Dec only" are unseen values found by
one-byte probes.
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
codes. Confidence: Hardware. Through `routing::bilinear_probe` on crowpi2 the peak ratios for
Cint 46/92/255 against 185 at 40, 80 and 120 kHz, and for Cin and Cout at 40 kHz, follow
`BilinearFilter::magnitude`: 16 comparisons, mean error 1.5 %, at 40 and 120 kHz all
within 1.1 %, the worst 11.5 % (one comparator-clock step on a 50-clock period at 80 kHz). At the largest ratio (Cint 255, Cout 1) tau is about
255 / f_clk and the corner about f_clk / 1600, so AARNN's 5-100 ms synaptic time constants
need CAB clocks of about 2.5-51 kHz, and 0.2-2 s homeostatic leaks 0.13-1.3 kHz, inside the
61 Hz-8 MHz the prescaler and Clock0 reach. On 7 Dec the same probe ran with the whole chip
on prescaled CAB clocks of 51.3 kHz down to 250 Hz (below): the model held at every clock,
including configurations with tau from 5 ms to 1.02 s (35 comparisons, mean 0.32 %; the 14
with tau 5-100 ms within 0.48 %).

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
with thresholds): the integrator A4 + A5 ramps up through A6 and down through A7, so

```
T = 1.50 (C4 + C5)(1/C6 + 1/C7) / f_clk + 1.96 / f_clk,  duty = (1/C7) / (1/C6 + 1/C7)
```

(Hardware, fitted on 44 sweeps; `routing::TriSqrOscillator`, see below).

The sine oscillator and the comparator threshold are in [README.md](README.md).

## Several circuits per chip

Each CAB has two op-amps, eight capacitor arrays and one comparator; the chip has one LUT
with its counter, shared by every CAB. A layout occupies a whole CAB (its switch bytes are a
template), so the packing unit is the CAB. `CabLayout::resources` records what each one takes:

| Layout | CAMs | Op-amps | Capacitors | Comparator | Chip-wide | Public placements | Working on the Pi.Ka | Confidence |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| OscillatorSine | OscillatorSine | 2 | A0-A7 | no | | CAB1, CAB4 | CAB1-CAB4 | Hardware |
| Comparator | Comparator | 0 | A0-A1 | yes | | CAB1 | CAB1 | Hardware |
| SawSqComparator | Comparator (options unknown) | 0 | A0-A1 | yes | | CAB1 | | Inferred |
| OscillatorSawSqr | OscillatorSawSqr | 2 | A0, A1, A5-A7 | yes | | CAB4 | | Hypothesis |
| OscillatorTriSqr | OscillatorTriSqr | 2 | A0-A7 | yes | | CAB1 | CAB1 | Inferred (integrator law Hardware) |
| FilterBiquad | FilterBiquad | 2 | A0-A7 | no | | CAB2, CAB3 | CAB2, CAB3 | Vendor |
| GainBilinearComparator | GainInv, FilterBilinear, Comparator | 2 | A1-A7 | yes | | CAB1, CAB4 | CAB1, CAB4 | Hardware |
| GainWaveComparator | GainInv, PeriodicWave, Comparator | 2 | A1-A7 | yes | LUT and counter, an IO input | CAB1, CAB4 | | Vendor |

Op-amp counts for the sonar layouts follow the generated CAM list and the datasheet's
counts (GainInv, FilterBilinear and PeriodicWave one op-amp each, a biquad two).

`routing::ChipComposition` builds a chip from a public design's banks 00-02 (clocks, power,
IO) and a layout per CAB; `primary_stream` frames several chips as a primary. Its notes:

- **errors** (refuses to build): an input that reads an empty CAB; two layouts wanting the
  LUT;
- **warnings**: a layout in a CAB where neither a public design nor a hardware check placed
  it; an input code no public design used at that placement; IO5 pointing at a comparator
  or analogue output the chip does not have.

`ChipComposition::measurable_oscillators` lists, for a composition, each oscillator that a
comparator can put on IO5P (directly, or through a band pass) and the IO5P selector for it;
`select_io5p` switches the selector, a one-byte live update. The paths that worked on
crowpi2:

| Oscillator | Read by | IO5P selector |
| --- | --- | --- |
| CAB4 | Comparator layout in CAB1 (`4osc_comp`) | A1 |
| CAB3 | GainBilinearComparator's comparator in CAB1 | A1 |
| CAB3 | GainBilinearComparator's comparator in CAB4 | A4 |
| CAB2 | CAB3's band pass, then CAB1's comparator | A1 |
| CAB1 | (IO5 analogue output, `4osc`) | none |

So every CAB can hold a working oscillator, several run together without disturbing the
measured one, and one oscillator per chip is measured at a time. The known input codes do
not yet let two comparators read two different oscillators on one chip.

All 21 public chips recompose byte for byte with no warnings. On hardware (below), an
oscillator built into CAB4 next to `4osc`'s CAB1 oscillator, and band passes built into
CAB2-3 next to `4osc_comp`'s comparator and oscillator, left the observed circuit unchanged,
and the four-CAB filter chain (oscillator, filter, two band passes, comparator) works when
programmed as a primary.

## IO cells

| Item | Content | Confidence |
| --- | --- | --- |
| Bank 02 byte 22 | IO5 mode: 08 analogue bypass out (`4osc`, `4osc_sq`, `4osc_sawsq`), 50 digital out (`4osc_dig`, `4osc_comp`), A0 in the sonar (IO5P = trigger input) | Inferred |
| Bank 01 byte 14, low nibble | IO5P digital source | Hardware |
| Bank 01 byte 13, low nibble | IO5N digital source | Hardware |
| Source codes | 1-4 comparator of CAB1-4, A-F Clock0-Clock5; the manual lists the six clocks, comparator/ADC outputs and a transfer-done flag | Hardware for 1 and 4 (CAB1's and CAB4's comparators, switched live), A (Clock0) and D (Clock3); 2, 3, B, C, E, F Inferred from the pattern |
| Bank 01 bytes 13-14, high nibbles | E/A and A in every design | unknown |
| Bank 02 bytes 9-20 | IO4, IO3, IO2, IO1 in three-byte slots (9-11, 12-14, 15-17, 18-20): `56 03` the sonar's output cell, `00 40` its input cell (bypass), `00 08` the unused ones, `46 03` IO1-3 in the IO6/IO7 state; byte 20 is 08 in every state | Hypothesis (slot order from the five channel states) |
| Bank 02 bytes 0-8 | IO-to-CAB connections, one byte per (CAB, pair of IO cells), one nibble per cell: byte 7 = CAB1 with IO1 (high) and IO2 (low), byte 3 = CAB1 with IO3/IO4, byte 1 = CAB4 with IO3/IO4; nibble 1 = input from the cell, C = output to it (FPAA1 `C1`: out IO1, in IO2; FPAA3 byte 1 `C1`: out IO3, in IO4; FPAA2 byte 7 `0C`: out IO2; FPAA4 byte 7 `10`: in IO1), 5 for the farther pair (FPAA2 byte 3 `50`: in IO3; FPAA4 byte 3 `05`: out IO4). Byte 6 high nibble = CAB1 to IO5 (80 for the sine oscillator, 50 for TriSqr); byte 2 `50` in the IO6/IO7 state | Hypothesis: fits all ten designs, but each code is seen once or twice and the bytes for CAB2/CAB3 and IO6/IO7 are not identified |
| Bank 01 bytes 2, 5, 7, 11, 12, 16-19, 21-22, 30-31 | LUT/counter and IO control: 30-31 are 02 FF everywhere; bytes 2 and 16 change when the LUT CAM moves from CAB1 to CAB4 (24/21, 03/09); bytes 11-12 when the input moves to IO7 | not decoded |

`routing::Io5Output` reads and writes the IO5 selection. Everything else in banks 01-02 is
carried as opaque bytes (`ChipDecode::opaque`): 418 of the 3734 bytes the ten designs write,
with bank 00 bytes 12-16.

## Hardware checks (crowpi2, 5 Dec 2026)

11:45-11:49 UTC, with `pika serve` stopped and the CLI on a separate state file. Every step
was one byte away from a public design and set a value that a public design has at that
bank and byte (or the reset value 0); every update was accepted (ACTIVATE, ERR_B high).
Afterwards the service's record was healed back onto the chips (Okika `4osc` primary and its
three live-change frames) and the service restarted; its record matched the backup taken
before. Data: `crates/aarnn-an231/tests/data/sweeps/{trisqr_*,two_osc_fpaa0,probe_chain_fpaa0}.csv`.

| Check | Change | Result |
| --- | --- | --- |
| IO5N selector | `4osc_dig` FPAA1 bank 01 byte 13 EA -> ED (ED is FPAA0's) | IO5N 149 -> 244 kHz (Clock3, as FPAA0's); IO5P stayed at Clock0 |
| IO5P selector | `4osc_dig` FPAA1 bank 01 byte 14 AA -> A1 (A1 is `4osc_comp`'s) | IO5P static (comparator 1, absent in that design); IO5N unchanged |
| CAB clock select | `4osc_sq` FPAA0 bank 04 byte 0 0C -> 0D (0D is FPAA3's) | 80.4 -> 309.5 kHz (x 3.85; Clock1 = 4 x Clock0), back to 80.4 kHz on restore |
| Integrator law (TriSqr) | `pika sweep` of FPAA0 bank 03 bytes 4, 5, 6, 7 (codes 8-248, capacitor arrays) | duty = (1/C7)/(1/C6 + 1/C7) within 0.003 at all 44 points; period linear in C4 + C5 within 0.33 % mean, 1.2 % max (K = 1.50, latency 1.96 clocks); short ramps of a few clocks quantised (up to 21 %) |
| Two oscillators per chip | `4osc` FPAA0 + the `4osc_comp` CAB4 oscillator (493 kHz codes), 38 bytes | CAB1's oscillator stayed at 80.18 kHz throughout (median; single readings that dip together on all four chips are measurement artefacts). CAB4's oscillation cannot be observed in this IO setup |
| Four CABs busy | `4osc_comp` FPAA0 + FilterBiquad in CAB3 and CAB2 (64 bytes) | CAB1's comparator kept slicing CAB4's oscillator at 80.1 kHz, duty 0.33, throughout |
| Bilinear probe (`routing::bilinear_probe`), built live | then CAB1 rebuilt as GainBilinearComparator: old comparator bytes cleared, new layout built up (44 bytes) | the comparator's control byte silences it when cleared and its new output reached IO5P (toggling during the build), but the finished chain gave no crossings at any comparator reference (GainInv Cin 1-255) or chain gain (bilinear Cin 255, biquad Cp 255) |

### Phase C and D (12:01-12:07 UTC, owner-approved probing)

With the owner's approval, novel values were allowed in the IO5P selector (bank 01 byte 14)
and the filter-input byte (CAB bank B byte 6). Every step was logged on crowpi2
(`~/routing-exp/phaseC.log`, `phaseD.log`; summary in `tests/data/sweeps/phase_cd_fpaa0.csv`)
with the status pins, `vcgencmd get_throttled` and the SoC temperature: 120 steps, no
anomaly (pins high throughout, no throttling flags, at most 2.5 C above the baseline). Each
composition was programmed as a primary whose banks 00-02 are `4osc_comp`'s, so the IO pads
stayed in a public configuration; chips 1-3 kept `4osc_comp`.

| Step | Result |
| --- | --- |
| OscillatorTriSqr in CAB1-4, IO5P selector A1-A4 | IO5P static throughout: the TriSqr's square is not its CAB comparator's output (in `4osc_sq` it leaves through the analogue IO5 path) |
| F1, F2: GainBilinearComparator in CAB1 (sonar FPAA3 bytes), oscillator in CAB3, oscillator in CAB4 | IO5P 80.14 kHz with the 80 kHz codes in CAB3, 271-272 kHz with the 277 kHz codes: CAB3 holds a working oscillator, and this comparator reads it |
| F3: the same layout in CAB4 (FPAA1 bytes), oscillators in CAB3 and CAB1; selector A1 -> A4 -> A1 live | A1 static (no comparator in CAB1), A4 80.13 kHz (CAB4's comparator reading CAB3), A1 static again |
| G1, G2: oscillator in CAB2, band pass in CAB3, comparator in CAB1 | 80.15 kHz and 270-273 kHz: CAB2 holds a working oscillator, read through the band pass |
| The probe programmed as a primary | IO5P 80.13 kHz: the chain carries the oscillator. The live byte-by-byte build stayed silent, probably because partly built switched-capacitor loops saturated and stayed there without a reset |
| Filter input byte (B6) 20 -> 08, 10, 40, 80, 04, 02, 01, back to 20 between | 40 and 80 silence the chain; the others change its amplitude (duty 0.28-0.44 against 0.48 at 20). Not decoded further |
| FilterBilinear magnitude: band passes at gain 1 (Cp 0D), comparator reference set by the GainInv (Cin 10-98), Cint 46/92/185/255 at 40/80/120 kHz, Cin 10/14/18 and Cout 8/10/14/18 at 40 kHz, one-value `pika sweep`s restored after each | peak ratios follow `BilinearFilter::magnitude` (table below); the comparator reference scales with the GainInv's Cin (halving Cin doubled peak / threshold: 2.52/1.27) |

| f | Change (against Cint 185, Cin = Cout = 12) | Measured peak ratio | Model | Error |
| --- | --- | --- | --- | --- |
| 40 kHz | Cint 46 / 92 / 255 | 1.358 / 1.249 / 0.836 | 1.366 / 1.259 / 0.835 | -0.6 / -0.8 / +0.1 % |
| 80 kHz | Cint 46 / 92 / 255 | 1.902 / 1.380 / 0.763 | 1.962 / 1.560 / 0.768 | -3.0 / -11.5 / -0.7 % |
| 120 kHz | Cint 46 / 92 / 255 | 2.475 / 1.715 / 0.747 | 2.449 / 1.723 / 0.749 | +1.1 / -0.4 / -0.3 % |
| 40 kHz | Cin 10 / 14 / 18 | 0.834 / 1.166 / 1.442 | 0.833 / 1.167 / 1.500 | +0.1 / -0.0 / -3.9 % |
| 40 kHz | Cout 8 / 10 / 14 / 18 | 1.184 / 1.095 / 0.918 / 0.783 | 1.186 / 1.090 / 0.918 / 0.780 | -0.2 / +0.5 / -0.0 / +0.4 % |

The comparator is clocked at 4 MHz, so its duty is quantised to 1/50 of a period at 80 kHz;
the 80 kHz Cint 92 point is one clock step off. Data: `tests/data/sweeps/bilinear_*.csv`,
checked by `bilinear_filter_matches_the_hardware_ratios`. The board was healed back onto
the service's record (Okika `4osc` and its live changes) at 12:06:53 UTC and matched the
backup.

## Slow CAB clocks (crowpi2, 7 Dec 2026)

AARNN's synaptic branches need tau = 5-100 ms, which the FilterBilinear section reaches only
on a slow CAB clock. The question was whether the switched-capacitor filter keeps its model
when each clock phase lasts up to milliseconds (charge leaking off the held capacitors would
add damping and pull the pole inwards).

Procedure (06:53:58-07:06:29 UTC, `pika serve` stopped, a separate CLI build and record):
the 5 Dec probe primary (`~/routing-exp/G/PROBE.ahf` on crowpi2: the probe in chip 0,
`4osc_comp` in chips 1-3), band passes at gain 1 (Cp 0D), reference 0x98, the CAB4
oscillator tuned to 40.17 kHz at 4 MHz, and one Cint pass at 4 MHz as the baseline (it
reproduced 5 Dec: -0.8/-0.5/-0.6 %). Then the clock was lowered only with one-byte
WRITE_DATA_CLK pokes of bank 00 byte 9 (SYS1 prescaler) and byte 7 (Clock0 divider), the
operations decoded on 5 Dec, to 51.3 kHz (codes 39, 2), 10 kHz (200, 2), 2.5 kHz (100, 16),
1 kHz (250, 16) and 250 Hz (250, 64). Every CAB runs on Clock0, so the oscillator, the band
passes and the comparator slowed with the filter: the oscillator stayed at 0.01004 of the
clock at every setting (514.7, 100.37, 25.09, 10.03, 2.508 Hz; within 0.12 % of its 4 MHz
ratio), which also confirms the decoded divider codes. At each clock: set A, Cint 46/92/255
against 185 (Cin = Cout = 12, the 5 Dec set), and set C, Cout 1/2/4/8 against 12 at Cin 12,
Cint 255 (tau up to 255.5 / f_clk), three repeats, each code a one-byte poke followed by a
settling wait of at least 7.8 of the slowest taus. The comparator was read with `pika
measure --expected-hz` (a spaced burst of 400 reads per period over 20-40 periods, duty
counted over whole periods only by `measure::whole_period_duty`). Readings whose frequency
was more than 1 % off the clock's median were dropped (3 of 33 at 51.3 kHz, bursts the
scheduler interrupted).

| CAB clock | Oscillator | Set A tau | Set A peak ratio, measured / model (Cint 46, 92, 255) | Set C tau at Cout 1 | Set C peak ratio, measured / model (Cout 1, 2, 4, 8) | Reference level |
| --- | --- | --- | --- | --- | --- | --- |
| 4 MHz (baseline) | 40.17 kHz | 1.1-5.4 us | 1.356/1.367, 1.254/1.260, 0.829/0.835 | | | 1.779 |
| 51.3 kHz | 514.7 Hz | 0.08-0.42 ms | 1.396/1.367, 1.255/1.260, 0.836/0.835 | 4.98 ms | 1.272/1.262, 1.248/1.252, 1.220/1.220, 1.122/1.120 | 1.696 |
| 10 kHz | 100.4 Hz | 0.43-2.2 ms | 1.364/1.367, 1.258/1.260, 0.837/0.835 | 25.6 ms | 1.264/1.262, 1.254/1.252, 1.214/1.220, 1.124/1.120 | 1.695 |
| 2.5 kHz | 25.09 Hz | 1.7-8.7 ms | 1.362/1.367, 1.254/1.260, 0.834/0.835 | 102 ms | 1.265/1.262, 1.257/1.252, 1.222/1.220, 1.123/1.120 | 1.698 |
| 1 kHz | 10.03 Hz | 4.3-22 ms | 1.363/1.367, 1.256/1.260, 0.837/0.835 | 256 ms | 1.266/1.262, 1.254/1.252, 1.222/1.220, 1.121/1.120 | 1.693 |
| 250 Hz | 2.508 Hz | 17-87 ms | 1.362/1.367, 1.256/1.260, 0.836/0.835 | 1.02 s | 1.265/1.262, 1.257/1.252, 1.219/1.220, 1.120/1.120 (one repeat) | 1.687 |

Set A's tau range runs from Cint 46 to Cint 255; the reference level is the Cint 185
reference's peak / threshold (1 / cos(pi duty)).

- **Fit.** 35 comparisons at the prescaled clocks: mean error 0.32 %, max 2.09 % (51.3 kHz,
  Cint 46; 2.44 % if the interrupted bursts are kept), every one inside one comparator clock
  of duty quantisation (the comparator runs on the same clock, 99.6 clocks per period). The
  14 comparisons with tau 5-100 ms: mean 0.24 %, max 0.48 %. The 7 with tau 102 ms-1.02 s:
  mean 0.23 %, max 0.39 %.
- **No leak shows.** Between 51.3 kHz and 250 Hz (clock periods of 20 us to 4 ms) the
  reference level stayed within 0.6 % (1.696 to 1.687). The small fall at 250 Hz is what a
  leak worth about 0.13 units of Cout per clock period would give; a leak conductance's
  equivalent capacitor scales as 1 / f_clk, so at 2.5 kHz that bound is about 0.013 units,
  about 1.3 % of tau for Cout 1 (tau 100 ms). It could equally be noise or a drift elsewhere
  in the chain. Set C's ratios hardly show a leak (at Cout 1 the signal is 16 times above
  the corner, where the magnitude depends on Cin / Cint only), so the level is the evidence
  here.
- **What this does and does not show.** The probe's oscillator and band passes slow with the
  clock, so every point is at the same signal frequency relative to the clock (0.01); the
  corners were moved past the signal with the capacitors, not swept in frequency at a fixed
  clock. The 4 MHz level (1.779, measured with the chunked sampler of `pika sweep`) is not
  comparable with the spaced-burst levels.
- **Update stall.** None: all 196 logged steps (one-byte pokes, including up to two clock
  changes per setting) kept CFGFLG_B, ACTIVATE and ERR_B high. The stall seen on 5 Dec came
  from full 8-byte oscillator code sets on prescaled clocks; none was sent here (the
  oscillator was tuned at 4 MHz before prescaling).
- **Stopped on the temperature guard.** No throttling at any step (`vcgencmd
  get_throttled` 0x0). The SoC warmed from 56.0 C to 59-60 C within three minutes and stayed
  there: `pika measure --expected-hz` busy-waits between reads, holding a core for the whole
  burst (1.2-8 s from 2.5 kHz down to 250 Hz). At 07:05:19 a reading of 60.3 C crossed the run's 4 C
  guard, so the run stopped (after one of three set C repeats at 250 Hz) and the board was
  restored. A 130 Hz clock (2 s leaks) was not run.

Afterwards the service's record was healed back onto the chips (`pika heal`, primary 445 B
plus 69 B of live frames, 134 ms) with the production binary and `pika serve` restarted
at 07:06:29 UTC; its record and `caps.json` matched the backups taken before, status ready,
the gateway reported the board usable, and chips 0-2 ran slow rhythms again (8.34, 12.61,
7.94 Hz) and chip 3 its 487 kHz oscillator. Data:
`tests/data/sweeps/bilinear_slow_fpaa0.csv` (every reading) and `slow_tau_steps_fpaa0.csv`
(every logged step), checked by
`bilinear_filter_holds_at_synaptic_clocks` and `slow_tau_run_stopped_at_its_temperature_limit`;
the full log is `~/slowtau-exp/exp.log` on crowpi2.

## LUT input into the filter (crowpi2, 7 Dec 2026)

`synaptic_filter`'s remaining blocker was a spike input: the Pi.Ka gives a kernel no
analogue input, and IO5 must never be driven. The one on-chip source a host can shape is
the PeriodicWave LUT (256 samples, banks 10-17, written like any configuration data).
FPAASonar FPAA1 already holds a PeriodicWave (CAB1, GainWaveComparator) and a FilterBilinear
(CAB4, GainBilinearComparator) on one chip, so the probe is FPAA1 itself,
`routing::lut_filter_probe`. It keeps CAB1-4, the LUT and the bank 01 LUT/counter bytes of
FPAA1, sets bank 00 byte 8 to FPAA1's 1D (Clock2 powered, the LUT CAB's clock) and IO5P to
comparator 4. Banks 00-02 are otherwise `4osc_comp`'s, so no IO cell is an input or an
output. Apart from IO5P (A4, checked on 5 Dec), every byte is a public design's value at
that bank and byte; `lut_filter_probe_is_built_from_public_bytes_only` checks this.

Procedure (08:21:52-08:38:03 UTC, `pika serve` stopped, a separate CLI build and record,
1187 logged steps). The probe was programmed as a primary (chips 1-3 `4osc_comp`). The
filter-input byte (CAB4 bank B byte 6) and the comparator input (byte 29) were probed one
value at a time and healed back to FPAA1's value after each. The LUT was replaced by
waveform data only: FPAA1's own (two 40 kHz periods at 2 MHz, then silence), one period,
silence, a positive or negative half-period step, and five whole sine periods. Filter and
GainInv capacitors were changed with one-byte pokes. IO5P was read with 25-50 ms bursts of
4 MS/s spaced samples (`pika measure --trace`; 1.5 s at 40 kS/s on the 10 kHz clock), and
each trace was folded at the LUT period (128 us at 4 MHz). Summary of all 210 traces: `tests/data/sweeps/lut_filter_probe_fpaa0.csv`.

| Configuration | Comparator output |
| --- | --- |
| FPAA1 as is (B6 08), FPAA1 threshold (GainInv Cin 99); IO5P on comparator 1 or 4 | static low: the LUT plays without the sonar's IO5 trigger input, but this path stays below the threshold |
| B6 08, threshold lowered (GainInv Cin 20, 08, 02, 01) | locked to the LUT period (fold contrast 0.75-0.93), with the band passes' ringing after each LUT burst: the LUT reaches the comparator through the filter and both band passes |
| B6 08, LUT two periods / one / step / silence (Cin 08) | 3.2 / 2.1 / 2.2 / 0.2 bursts per LUT period; silence gives nothing (high 0.006) |
| B6 08, five-period LUT sine (39.06 kHz), filter capacitor sweeps at 4 MHz | Cin ratios 10/14/18 against 12: 0.834/1.177/1.499, model 0.833/1.167/1.500 (within 0.9 %); Cint and Cout move it the model's way but by up to 6.9 % more or less (mean error over all 10 ratios 3.3 %) |
| the same on 51.3 kHz and 10 kHz clocks (prescaler only, so the LUT clock stays half of Clock0; LUT sine 500.8 Hz and 97.66 Hz) | Cint 46/92 ratios 10-17 % below the model, Cint 255 4-5 % above, Cout 1-8 ratios 1-5 % above (`lut_filter_sine_slow_fpaa0.csv`) |
| B6 00, 01, 02, 04, 20, 40, 80 (FPAA1 threshold) | static low |
| B6 10 | locked to the LUT: two 8.5 us bursts per period for FPAA1's LUT, one for one period, none for silence, a 63.5 us burst (the whole positive half) for the step. Unchanged by the filter (Cint 46-255, Cin 10-18, Cin = Cout 1-12 at Cint 255: tau 1-64 us) and by every B29 value, but the burst length follows the GainInv reference (5.5/8.5/11.5 us for Cin FF/99/20): the LUT reaches the comparator without the filter |
| B6 08, comparator input B29 10-1F (one value at a time), steps of either sign | 1A (FPAA1's) and 1B are locked to the LUT; 10-13, 15-17, 1E, 1F static low; 14 static high; 1D, 18 static (high or low with the step sign or tau); 19, 1C unlocked |
| B6 08, B29 1B, negative step, filter tau varied | DC-coupled (high for most of the step, unlike the band-pass edges at 1A); time above threshold rises with tau: 0.655, 0.668, 0.705, 0.734 for Cint 46/92/185/255 (tau 1.1-5.4 us), 0.79, 0.80, 0.91 for Cin = Cout 8/4/2 at Cint 255, always high at Cout 1 (tau 64 us). The same on a 10 kHz clock (0.653-0.917; tau 0.43-25.6 ms), within 0.015 |

- **What this shows.** A host-written LUT pattern reaches the FilterBilinear through
  FPAA1's own input selection (B6 = 08). Two observations show the filter is in that path:
  Cin scales the output as the filter's gain within 0.9 % on the LUT sine, and a long tau
  silences what the band passes pass. Patterns survive (two periods, one period, a step,
  silence), and LUT data writes are configuration data, so a spike train can be written.
- **What it does not show.** The filter's own output, and with it the tau of a filtered
  spike or step, is not read directly. Through FPAA1's comparator input (1A) the band passes
  remove everything but the edges. B29 = 1B gives a DC-coupled, LUT-locked readout whose
  time above threshold grows with tau the same way at 4 MHz and on a 10 kHz clock. That
  readout rings once after each step, so it is probably a band-pass op-amp's second node
  rather than the filter output, and no model was fitted to it. On the LUT sine, the Cint
  and Cout ratios deviate from `BilinearFilter::magnitude` by up to 6.9 % at 4 MHz and 17 %
  on prescaled clocks, against at most 0.48 % with the oscillator as the source. Two
  possible causes, not tested: the LUT is a staircase held for two filter clocks, or part of
  the LUT signal bypasses the filter.
- **B6 = 10.** It is a second route from CAB1, but it skips the filter. It sends the LUT
  straight to the comparator: a host-written LUT then sets the comparator output directly,
  a digital pattern generator rather than a filter input.
- **Not done.** Slower LUT clocks: the LUT CAB runs on Clock2, whose divider (bank 00 byte 5)
  is not one of the decoded clock operations, so only the prescaler slows the LUT and filter
  together. No bank 01/02 routing byte beyond the public values was needed or tried.
- **Clock mistake, voided data.** After the slow-clock run, chip 0 stayed on the 10 kHz clock
  (prescaler code 200). Later whole-design updates wrote byte 9 = 0 with WRITE_DATA, which
  does not reload the clock, so two B29 scans (`bb_`, `bc_`) ran on the prescaled clock. They
  are left out of the summary, and the scan was repeated after the clock was set back with
  two WRITE_DATA_CLK pokes (`bd_`). Update frames that change bank 00 should use
  WRITE_DATA_CLK.

Sleep-based spaced sampling (`Gpio::sample_spaced`, 7 Dec): a wait longer than 0.3 ms
sleeps until 0.2 ms before the read and spins only for the rest. Okika `4osc` on chip 0,
prescaled to 4.913 Hz, read 4.913 Hz with both samplers (duty 0.5483/0.5456 new, 0.5487
spinning). The new sampler used 29 % of a core instead of 100 %, and the SoC stayed at
56.0 C where the spinning burst warmed it by 1.9 C. At 157 Hz (16 us spacing) both spin,
as designed (`spaced_sampler_check_fpaa0.csv`). The whole run stayed within 1 C of its
56.9 C baseline, with no throttling and the pins high at every step
(`spike_input_steps_fpaa0.csv`).

The board was restored at 08:38:28 UTC (`pika heal` of the service's record with the
production binary, then `pika serve`). Its record and `caps.json` matched the backups,
status was ready and the gateway reported it usable. Chips 0-2 ran their rhythms again
(8.35, 12.62, 7.94 Hz) and chip 3 ran its 490 kHz oscillator. Raw traces and the log are
in `~/spike-exp` on crowpi2.

What is verified on hardware: the IO5 output selectors (codes 1, 4, A, D) and live
measurement switching, the CAB clock select, the switched-capacitor integrator law in
OscillatorTriSqr, the FilterBilinear low-pass model (gain Cin/Cout, time constant
(2 Cint + Cout)/(2 Cout f_clk)) at a 4 MHz CAB clock and on prescaled clocks of
51.3 kHz-250 Hz with tau from 5 ms to 1.02 s, the SYS1 prescaler and Clock0 divider codes
as the clock of every CAB on Clock0 (oscillator, filter, band passes and comparator slowed
together), the GainInv gain as a comparator reference, oscillators
in all four CABs, several circuits per chip running together, and a host-written LUT
(PeriodicWave) reaching the FilterBilinear through FPAA1's B6 = 08 (gain within 0.9 %).

## What is still unknown

- The meaning of the switch bytes inside a layout. New CAM combinations (SumFilter,
  Integrator, Multiplier, Hold, DelayLine and others) cannot be built until a public design
  shows them or the four-byte switch groups are understood.
- A general input-select formula. Only the eleven (layout, destination, source) pairs above
  are known (four of them now also checked on hardware).
- The IO routing in bank 02 bytes 0-8 and most of bank 01, so an external input or an
  analogue output cannot be routed to a new place.
- Bank 00 bytes 11-16.
- On the Pi.Ka, a kernel has no analogue input (the Pi only reads IO5P/IO5N), so any
  hardware kernel must take its input from an on-chip source (the LUT through
  PeriodicWave, an oscillator, or a reference changed by reconfiguration), and its output
  must reach IO5 through a comparator (CAB1 or CAB4 shown; codes 2 and 3 untried).
- A direct readout of the filter output, so the tau of a LUT spike or step can be measured;
  why the LUT path's Cint/Cout ratios deviate from the model (up to 17 % on slow clocks).
- The meaning of the filter-input byte (bank B byte 6) beyond `20`, `08` and `10`, and why a live
  byte-by-byte build of the probe stayed silent where the same bytes as a primary work.
- The FilterBilinear frequency response at a fixed slow clock: the probe's oscillator and
  band passes share the filter's clock, so the slow-clock run compared it at one signal
  frequency (0.01 of the clock) only, and not below 250 Hz.

## Next experiments

1. **Slow-clock frequency response and 2 s leaks.** Done for tau 5 ms-1 s at one signal
   frequency (above). Still open: (a) retune the oscillator to 80 and 120 kHz at 4 MHz (as
   on 5 Dec, references 0x30 and 0x10), then prescale, to compare at 0.02 and 0.03 of a slow
   clock; (b) the 130 Hz clock (codes 250, 123) for 2 s leaks. First make the spaced burst
   sleep most of each wait instead of spinning, so a long burst does not warm the SoC
   into the temperature guard.
2. **A spike input.** Found: the LUT reaches the filter through FPAA1's B6 = 08 (above).
   Open: a readout of the filter output itself (the B29 = 1B node, or a comparator in
   another CAB reading CAB4), a model of the LUT path (why its ratios deviate), and a spike
   train written as LUT data and tracked against the Runner's synaptic kernel.
3. **Two measured oscillators per chip.** Find a comparator input code that reads CAB2 or
   CAB4 from a GainBilinearComparator, so comparators 1 and 4 can watch different CABs.
4. **More public designs**, particularly any exported `.ahf` with SumFilter, Integrator or
   Multiplier CAMs under a clear licence.
