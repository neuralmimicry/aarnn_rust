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
codes. Confidence: Hardware. Through `routing::bilinear_probe` on crowpi2 the peak ratios for
Cint 46/92/255 against 185 at 40, 80 and 120 kHz, and for Cin and Cout at 40 kHz, follow
`BilinearFilter::magnitude`: 16 comparisons, mean error 1.5 %, at 40 and 120 kHz all
within 1.1 %, the worst 11.5 % (one comparator-clock step on a 50-clock period at 80 kHz). At the largest ratio (Cint 255, Cout 1) tau is about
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

What is verified on hardware: the IO5 output selectors (codes 1, 4, A, D) and live
measurement switching, the CAB clock select, the switched-capacitor integrator law in
OscillatorTriSqr, the FilterBilinear low-pass model (gain Cin/Cout, time constant
(2 Cint + Cout)/(2 Cout f_clk)) at a 4 MHz CAB clock, the GainInv gain as a comparator
reference, oscillators in all four CABs, and several circuits per chip running together.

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
- The meaning of the filter-input byte (bank B byte 6) beyond `20`, and why a live
  byte-by-byte build of the probe stayed silent where the same bytes as a primary work.

## Next experiments

1. **Synaptic time constants.** Repeat the bilinear measurement on a prescaled CAB clock
   (2.5-51 kHz, set with the sanctioned clock operations) so the section's tau is 5-100 ms,
   measuring the comparator with spaced sampling.
2. **A spike input.** The PeriodicWave LUT can play a host-written spike train into a
   filter; that needs a layout with PeriodicWave feeding a FilterBilinear, unseen so far.
3. **Two measured oscillators per chip.** Find a comparator input code that reads CAB2 or
   CAB4 from a GainBilinearComparator, so comparators 1 and 4 can watch different CABs.
4. **More public designs**, particularly any exported `.ahf` with SumFilter, Integrator or
   Multiplier CAMs under a clear licence.
