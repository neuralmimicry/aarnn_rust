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
| GainBilinearComparator | sonar FPAA1 CAB4, FPAA3 CAB1 | caps, comparator input B6, filter input B29 (decoded 9 Dec) |
| GainWaveComparator | sonar FPAA1 CAB1, FPAA3 CAB4 | caps, gain input A25 + B17, B1-B8 (vary with the IO channel) |

Layouts relocate: Okika moved the oscillator from CAB1 to CAB4 with every byte equal, and
the sonar's CAB1/CAB4 swap changes only the input selects (Inferred, both from public
designs; `layouts_relocate_between_cabs`).

### Input selects

An input select is a byte of the form `1N` (or `N0`) whose nibble N names the source; the
GainBilinearComparator's comparator input (bank B byte 6) is instead one bit per op-amp of
each other CAB. Codes known, by layout and destination CAB:

| Layout, input | In CAB | Code | Source | Seen in |
| --- | --- | --- | --- | --- |
| FilterBiquad (A25) | 2 | F | CAB4 | sonar FPAA1/2/4/5 |
| FilterBiquad (A25) | 2 | B | CAB1 | sonar FPAA3 |
| FilterBiquad (A25) | 3 | 8 | CAB2 | all sonar states |
| Comparator (A17) | 1 | C | CAB4 (oscillator) | `4osc_comp` |
| Comparator (A17) | 1 | D | CAB4, its other op-amp | crowpi2 9 Dec |
| Comparator (A17) | 1 | A, B | CAB3 | crowpi2 9 Dec |
| Comparator (A17) | 1 | E, F | CAB2 | crowpi2 9 Dec |
| GainBilinearComparator, comparator (B6, one bit per op-amp) | 1 | 20, 10 | CAB3 | 20: sonar FPAA3; 10: crowpi2 9 Dec |
| GainBilinearComparator, comparator (B6) | 1 | 01, 02 | CAB2 | crowpi2 9 Dec |
| GainBilinearComparator, comparator (B6) | 1 | 04, 08 | CAB4 | crowpi2 9 Dec |
| GainBilinearComparator, comparator (B6) | 4 | 08, 04 | CAB3 | 08: sonar FPAA1/2/4/5; 04: crowpi2 9 Dec |
| GainBilinearComparator, comparator (B6) | 4 | 40, 80 | CAB2 | crowpi2 9 Dec |
| GainBilinearComparator, comparator (B6) | 4 | 10, 20 | CAB1 | 10: crowpi2 7 Dec (LUT) and 9 Dec; 20: 9 Dec |
| GainBilinearComparator, filter (B29) | 4 | A | CAB1 | sonar FPAA1/2/4/5 |
| GainBilinearComparator, filter (B29) | 4 | 8 | CAB2 | crowpi2 9 Dec |
| GainBilinearComparator, filter (B29) | 4 | C | CAB3 | crowpi2 9 Dec |
| GainBilinearComparator, filter (B29) | 1 | C | CAB4 | sonar FPAA3 |
| GainWaveComparator, gain (A25 high, B17 low) | 1 | 9 | IO line (IO2 or IO1) | sonar FPAA1, FPAA4 |
| GainWaveComparator, gain | 1 | 7 | IO line (IO3 or IO7) | sonar FPAA2, FPAA5 |
| GainWaveComparator, gain | 4 | F | IO line (IO4) | sonar FPAA3 |

Confidence: Hardware for every "crowpi2" row and for the public rows of the Comparator and
the GainBilinearComparator (9 Dec 2026, below: each candidate source CAB ran an oscillator
of its own frequency, so the frequency on IO5 named the source); Inferred for the biquad rows
(each code follows its source when the sonar moves it). Codes not in the table that were
tried gave a static output: A17 = 10-19 (15 high, the others low), B6 = 40/80 in CAB1 and
01/02 in CAB4 (presumably the layout's own op-amps, not shown), B29 = 1E in CAB4.

**Correction (9 Dec 2026).** Until 9 Dec this document read bank B byte 6 as the filter's
input and byte 29 as the comparator's: the sonar changes both bytes together when it swaps
CAB1 and CAB4, so the public designs could not tell them apart. The scans show the reverse:
byte 6 moves the comparator from source to source while byte 29 leaves it alone, and with a
comparator on the filter's output byte 29 moves the filter's input. Every probe built so far
is the same circuit under either reading (the sonar's chain: the filter reads the LUT or the
oscillator, the band passes follow the filter, the comparator reads the last band pass), so
no earlier measurement changes; only the labels do. The 7 Dec finding "B6 = 10 sends the LUT
to the comparator without the filter" is simply the comparator reading CAB1, and the 7 Dec
"B29 = 1B, a DC-coupled node after the filter" is the filter reading CAB1's other op-amp.

Codes depend on the destination and on the input port, and within a port each source CAB has
two codes (one per op-amp), so there is no general formula yet. Within a CAB, both ports list
the sources in the same order, nibble pairs ascending and B6 bit pairs descending: in CAB1 CAB3,
CAB4, CAB2 (A17 A-F; B6 20/10, 08/04, 02/01), in CAB4 CAB2, CAB1, CAB3 (B29 8, A, C; B6 80/40,
20/10, 08/04). `CabConfig::set_input`
accepts only the pairs in this table (`SOURCE_CODES`, `GBC_COMPARATOR_INPUT_CODES`). An external
input shares one CAB-side code between two IO cells; bank 02 completes the path.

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
with tau 5-100 ms within 0.48 %). On 9 Dec the ratios also held at 125 Hz and 62.7 Hz, with tau
up to 4.07 s (24 comparisons from 250 Hz down, mean 0.21 %, max 0.51 %). The chain's level
fell 0.68 % at 62.7 Hz, which a leak worth about 0.2 units of Cout would have explained. Timing
the filter the same evening ruled that out: a leak across CAB4's integrator is 2 ± 2 Cout
units x Hz, so tau at Cout 1 is within 3 ± 3 % of the model on 62.7 Hz ("The slow-clock leak,
timed").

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
comparator can put on IO5P or IO5N (directly, or through a band pass) and the selector for
it; `routed_paths` gives the ones the two selectors route now, and `select_io5(pin, cab)`
switches a selector, a one-byte live update. The paths that worked on crowpi2:

| Oscillator | Read by | Selector |
| --- | --- | --- |
| CAB4 | Comparator layout in CAB1 (`4osc_comp`) | IO5P A1 |
| CAB3 | GainBilinearComparator's comparator in CAB1 | IO5P A1 |
| CAB3 | GainBilinearComparator's comparator in CAB4 | IO5P A4, IO5N A4 |
| CAB2 | CAB3's band pass, then CAB1's comparator | IO5P A1 |
| CAB2 | GainBilinearComparator's comparator in CAB1 (B6 = 01) | IO5P A1 |
| CAB2 | Comparator layout in CAB1 (A17 = 1E) | IO5P A1 |
| CAB2 | GainBilinearComparator's comparator in CAB4 (B6 = 40/80) | IO5N A4 |
| CAB1 | (IO5 analogue output, `4osc`) | none |

So every CAB can hold a working oscillator, several run together without disturbing the
measured one, and since 9 Dec two oscillators per chip are measured at once, one per IO5 pin
(below): 8 per Pi.Ka. `routing::two_oscillator_chip` builds that chip.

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
| Source codes | 1-4 comparator of CAB1-4, A-F Clock0-Clock5; the manual lists the six clocks, comparator/ADC outputs and a transfer-done flag | Hardware for 1 and 4 (CAB1's and CAB4's comparators, switched live on IO5P; 4 on IO5N while IO5P carried 1, 9 Dec), A (Clock0) and D (Clock3); 2, 3, B, C, E, F Inferred from the pattern |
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
| Filter input byte (B6; the comparator input, see the 9 Dec correction) 20 -> 08, 10, 40, 80, 04, 02, 01, back to 20 between | 40 and 80 silence the chain; the others change its amplitude (duty 0.28-0.44 against 0.48 at 20). Not decoded further |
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
  restored. A 130 Hz clock (2 s leaks) was not run. (125 Hz and 62.7 Hz were run on 9 Dec
  with a sleeping sampler: "Slower CAB clocks" below.)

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

(Labels in this section follow the reading of the time, B6 the filter's input and B29 the
comparator's; on 9 Dec they turned out the other way round. See the correction under "Input
selects"; the circuit and the measurements are unchanged.)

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
51.3 kHz-250 Hz with tau from 5 ms to 1.02 s (its peak ratios also at 125 Hz and 62.7 Hz, tau
to 4.07 s, on 9 Dec; its phase and gain at Cout 1-2 on 1 kHz-62.7 Hz, with a leak of
2 ± 2 Cout units x Hz), the SYS1 prescaler and Clock0 divider codes
as the clock of every CAB on Clock0 (oscillator, filter, band passes and comparator slowed
together), the GainInv gain as a comparator reference, oscillators
in all four CABs, several circuits per chip running together, and a host-written LUT
(PeriodicWave) reaching the FilterBilinear through FPAA1's B6 = 08 (gain within 0.9 %).

## Comparator inputs and two measured outputs per chip (crowpi2, 9 Dec 2026)

Goal: two measured oscillators per chip, IO5P on one comparator and IO5N on another, each
reading a different oscillator and each retunable without disturbing the other.

Procedure (window 1, 06:56:11-07:08:08 UTC, `pika serve` stopped after its record and
`caps.json` were backed up): a separate CLI build of this branch (`~/pika/an231-mux` on
crowpi2) with its own record (`~/mux-exp/board.json`), chips 1-3 on Okika `4osc_comp`,
chip 0 composed from public layouts over `4osc_comp`'s banks 00-02 (`examples/mux_probe.rs`).
Each probe was one `pika poke` of one byte, followed by a status-pin, throttle and temperature
check and two chunked measurements of all eight IO5 lines, then healed back to the design value
(`mux_steps_fpaa0.csv` logs every step). Only bank B bytes 6 and 29 and bank A byte 17 of a
comparator CAB, and capacitor bytes, were probed; banks 00-02 only took whole public designs
plus the IO5 selector A4 on IO5N.

1. **Source scans** (`mux_scans_fpaa0.csv`). Oscillators of distinct frequencies sat in the
   other CABs (40 kHz in CAB1, 150 kHz in CAB2, 80 kHz in CAB3, 277 kHz in CAB4), so the
   frequency on IO5P named the comparator's source.
   - GainBilinearComparator bank B byte 29, every value 10-1F, in CAB4 (`muxA`) and CAB1
     (`muxB`): the comparator stayed on CAB3 (80.1 kHz) throughout. So byte 29 is not the
     comparator's input.
   - Bank B byte 6, each single bit: in CAB4, 04/08 = CAB3, 10/20 = CAB1 (40.2 kHz), 40/80 =
     CAB2 (147-148 kHz), 01/02 static; in CAB1, 01/02 = CAB2, 04/08 = CAB4 (271-272 kHz),
     10/20 = CAB3, 40/80 static. So byte 6 is the comparator's input, a bit per op-amp.
   - Okika's Comparator layout in CAB1, bank A byte 17 (`muxD`): 1A/1B = CAB3, 1C/1D = CAB4,
     1E/1F = CAB2; 10-19 static (15 high, the others low).
   - Diagnostics in `muxA`: raising CAB3's coupling capacitor (bank 07 byte 3, 3C -> 50) moved
     IO5P from 80.1 to 92.3 kHz, the same byte in CAB2 did not; CAB4's GainInv Cin (bank 09
     byte 3, 99 -> 60) raised the comparator's duty from 0.37 to 0.42, as a threshold
     proportional to Cin predicts (0.420).
2. **The filter's input** (`muxF`, scans `F1*_B29`). Okika's comparator in CAB1 on CAB4's
   second op-amp (A17 = 1D) reads CAB4's FilterBilinear output once its threshold is lowered
   (bank 03 byte 1 = 20): bank B byte 29 of CAB4 = 18 gave CAB2's 149 kHz, 1C CAB3's 80.1 kHz,
   1E and FPAA1's 1A (CAB1, a comparator, no signal) nothing. A17 = 1C (CAB4's first op-amp)
   stayed high (a DC level, presumably the GainInv). At the default threshold the filter
   output never crossed. So byte 29 is the filter's input, and this is the direct filter
   readout that the LUT work lacked (amplitude only so far).
3. **Two measured oscillators** (`mux_two_slots_fpaa0.csv`). `muxG`: FPAA3's
   GainBilinearComparator in CAB1 with B6 = 01 (CAB2), Okika's 150 kHz oscillator in CAB2, its
   80 kHz oscillator in CAB3, FPAA1's GainBilinearComparator in CAB4 (B6 = 08, CAB3),
   IO5P = A1, IO5N = A4 (bank 01 byte 13). `muxK`: the same with Okika's Comparator in CAB1
   (A17 = 1E). Each pin was then retuned alone with a capacitor-only update frame (eight
   bytes of one oscillator, synthesised for the target):

   | Design, step | IO5P (CAB2) | IO5N (CAB3) |
   | --- | --- | --- |
   | muxG base | 148.38 kHz | 80.13 kHz |
   | muxG, CAB2 to 120 / 180 kHz | 118.4-119.2 / 176.7-178.2 kHz | 80.13 kHz (one read 78.7, an interrupted burst) |
   | muxG, CAB3 to 60 / 100 kHz | 148.40 / 146.5-148.3 kHz | 59.97 / 98.5-99.3 kHz |
   | muxK base | 148.40 kHz | 80.12 kHz |
   | muxK, CAB2 to 120 / 180 kHz | 119.13 / 176.8-177.4 kHz | 80.12-80.13 kHz |
   | muxK, CAB3 to 60 / 100 kHz | 148.39 kHz | 59.94 / 99.3-100.0 kHz |

   Both pins were read by the same chunked measurement. A retune moved its own pin to within
   1.6 % of the oscillator model's prediction for the nominal codes (the model's open-loop
   accuracy on Okika's designs; 120/180/60/100 kHz read -0.7 to -1.4, -1.4 to -1.6, -0.1,
   -0.4 to -1.1 %) and left the other pin within 0.1 % (chunks the scheduler interrupted read
   up to 2 % low, on either pin).

Result (Hardware): two oscillators per chip are measured at once, so a Pi.Ka gives 8 measured
oscillators (it was 4), each retunable live and independently. The 7 Dec LUT finding fits
the new reading too: B6 = 10 in CAB4 is the comparator reading CAB1 (the LUT) directly, and
FPAA1's B6 = 08 is the comparator reading the end of the chain (CAB3).

What `pika serve` and the pool needed to use IO5N slots (done since, see "Two measured slots
in pika serve" below): the service's `measure`/`rhythm` operations take a pin per slot, the
record of a chip's layout says which oscillator each pin carries
(`ChipComposition::routed_paths`), and the lease code allows two measured slots per chip, one
per pin. The primary configuration itself must be a two-comparator design such as
`two_oscillator_chip`'s; Okika's `4osc_comp` routes only one.

## Band-pass biquad (crowpi2, 9 Dec 2026)

Goal: measure FPAASonar's FilterBiquad band pass against `BandPassBiquad`'s model (f0, Q, G)
with capacitor-only changes, at 4 MHz and on theta/gamma-rate clocks.

Probe (`routing::biquad_probe`, `examples/biquad_probe.rs`): chip 0 over `4osc_comp`'s banks
00-02 with an oscillator in CAB2, the sonar's FilterBiquad in CAB3 reading it (A25 = 18, as in
every sonar state) with Cp = C4 (gain 1: CB 140, C4 13, C3 9, CA 296, C2 19; f0 40.90 kHz,
Q 0.692 at 4 MHz), FPAA3's GainBilinearComparator in CAB1 reading the band pass (B6 = 20) on
IO5P, and FPAA1's GainBilinearComparator in CAB4 reading the oscillator (B6 = 40) on IO5N as an
amplitude reference. Both comparators keep the sonar's GainInv (Cin 99), so their thresholds
are nominally equal; a duty gives peak / threshold = 1 / cos(pi duty). Window 1 ran the
oscillator sweep (06:56-07:08, below); window 2 (07:28:24-07:33:47 UTC, the same procedure,
the temperature baseline taken with `pika serve` running and every series paced and cooled)
ran the capacitor pokes, the other op-amps and the slow clocks. Data:
`biquad_bandpass_fpaa0.csv`, `prescaled_spaced_fpaa0.csv`; tests in
`tests/biquad_band_pass.rs`.

1. **Capacitors at a fixed 40.19 kHz input** (one byte at a time, each healed; ratio of the
   band-pass level to the mean of that byte's healed reads, against `magnitude` at the same
   frequency). C3 (3-30) and C2 (6-60) moved f0 from 23 to 75 kHz past the input, C4 (8-26)
   set Q and gain, Cp (6-24) the gain, CB2 (35, 140) and CA1 (74, 208) f0 and Q.
   - The 27 pokes that keep the band pass at or below its design level and C2 / CA (the
     coupling into the second integrator) at or below the design's follow the model with a
     mean error of 0.76 % (max 1.9 %): C3 alone traces |H| from 1.00 down to 0.51 (f/f0 from
     1.0 to 0.54 and 1.7), and Cp 6/8/10 against 13 read 0.462/0.613/0.767 (model
     0.462/0.615/0.769), a pure gain.
   - The other 11 all read below the model. Cp 16-24 and C4 8-10 (gain 1.23-1.85) read 6-17 %
     low: the band pass compresses above about 1.2 times its design level with this input (the
     design level is 2.5 comparator thresholds), an output limit (Inferred). C2 24-60 and CA1
     74 (C2 / CA 1.26-3.2 times the design's, band pass at or below its design level) read
     2-12 % low. That is not the low-pass node's level: the same node read correctly at 1.42
     times that level at 16 kHz (item 2). The cause is open (Hypothesis: incomplete settling
     of the larger coupling charge in a 4 MHz clock phase).
2. **The second op-amp is the low pass** (comparator 1 on CAB3's other op-amp, B6 = 10,
   oscillator retuned). Its level follows V_lp = C2 / (CA w T) V_bp, a second-order low pass
   with DC gain Cp / C3 at the same f0 and Q: 1.446/1.332/1.018/0.581 against 1.418/1.333/
   1.017/0.599 at 16/25/40/60 kHz (within 3 %); at 100 kHz its predicted peak, 0.6 of the
   threshold, never crossed, and the comparator stayed silent. So one FilterBiquad gives a band pass and a resonant low pass
   at once, on two comparators.
3. **Oscillator sweep, fixed capacitors** (16-120 kHz, ratio to the reference comparator,
   relative to the model): within 2.1 % at 16, 40 and 45 kHz but up to 12.5 % off elsewhere
   (mean 5.6 %), and with the reference on the oscillator's other op-amp (B6 = 80, 9
   frequencies) mean 3.2 %, range -7.5 to +2.7 %. Two frequencies (30, 80 kHz) read different
   band-pass levels in the two windows with the same codes. The synthesised oscillator codes
   change the amplitude-control ratios from one frequency to the next, so the waveform (and
   its harmonics, which the comparator's sine assumption ignores) changes with them; a
   reference on the oscillator cannot cancel that exactly. Moving f0 past a fixed input
   (item 1) is the clean measurement; this sweep is consistent with it but not a test of it.
4. **Theta and gamma clocks.** The whole chip prescaled with WRITE_DATA_CLK pokes (SYS1 250,
   Clock0 4 then 20; set back explicitly to 0/2 afterwards and checked at 4 MHz): CAB clocks
   of 4 kHz and 800 Hz put the oscillator at 40.155 and 8.031 Hz and the band pass's centre at
   40.9 and 8.18 Hz. Read with the sleep-based spaced sampler (duty over whole periods),
   C3 5 / C3 16 / Cp 8 against the design gave 0.957/0.879/0.614 at 4 kHz and
   0.953/0.878/0.617 at 800 Hz, against 0.961/0.868/0.615 from the model and
   0.955/0.884/0.613 at 4 MHz: within 1.4 % of both. The band pass keeps its shape at
   rhythm rates.

Confidence: Hardware for the centre, Q and gain relations of `BandPassBiquad` (C2 C3 / (CA CB)
sets f0, CB w0T / C4 sets Q, Cp / C4 the gain) within the range above, at 4 MHz, 4 kHz and 800
Hz; Hardware for the low-pass output of the second op-amp; Inferred for the band pass's
compression, Hypothesis for the large-C2 deviation. `BandPassBiquad::magnitude` is the analogue
prototype at the warped centre (27 ratios: mean 0.76 %, max 1.9 %). `sampled_magnitude`, a
sampled-data two-integrator loop with the damping capacitor switched without delay, fits them
closer (mean 0.38 %, max 0.97 %; with the damping delayed by a clock 1.41 %, 3.2 %); its
topology is a Hypothesis chosen by that fit, since the vendor code gives only the design
equations. The two forms agree at the centre (gain Cp / C4) and differ by 3-4 % at 2-3 % of the
clock, where the oscillator sweep cannot tell them apart.

What it gives AARNN: a frequency-selective stage (centre 8-41 Hz measured, any centre the
clock and C2 C3 / (CA CB) reach) with a resonant low pass on the same CAB, for resonance or
band-limited coupling between layer rhythms. No kernel uses it yet, so no circuit record was
logged (the provenance rule asks for a kernel it serves better).

### Two measured oscillators on rhythm clocks (window 2)

`muxG` (above) with chip 0 prescaled to a 1 kHz CAB clock (SYS1 250, Clock0 16) and then
250 Hz (Clock0 64), both pins read by one spaced burst:

| Clock | IO5P (CAB2) | IO5N (CAB3) | One-byte retune (coupling capacitor) | The other pin |
| --- | --- | --- | --- | --- |
| 1 kHz | 37.51 Hz | 19.61 Hz | CAB3 3C -> 50: IO5N 23.09 Hz (model 23.06 from the healed 19.97) | IO5P 37.51-37.55 |
| 1 kHz | | | CAB2 78 -> 5A: IO5P 32.48 Hz (model 32.48) | IO5N 19.61-19.65 |
| 250 Hz | 9.39 Hz | 4.10 Hz | CAB3 3C -> 50: IO5N 5.78 Hz (model 5.78 from the 4 MHz ratio) | IO5P 9.39 |

So both slots also run, and retune independently, at beta/theta rates. One caveat: Okika's
80 kHz codes in CAB3 ran slow on the slow clocks (19.61 Hz at 1 kHz, 2.1 % below 0.025 of the
clock, and 19.97 Hz after a poke and heal; 4.10 Hz at 250 Hz, 18 % slow, with its comparator
duty down from 0.35 to 0.31, so a smaller amplitude), while CAB2's 150 kHz codes ran 1.1-1.2 %
fast and the biquad probe's 40 kHz oscillator held its ratio within 0.1 %. With a larger
coupling capacitor (50) the CAB3 oscillator ran at the model's frequency. So a weakly
regenerating code set can drift on slow clocks; pika serve's measured calibration
(CapTable at the working clock) covers this, open-loop synthesis does not. After the clock was
set back, chip 0's oscillators read 1.7-1.8 % low in the next chunked measurement, but so did
the three untouched chips (a sampler timing artefact), and the band-pass probe read its exact
4 MHz frequency after its own clock restore.

The board was restored after window 2 at 07:33:47 UTC (`pika heal` of the service's record
with the production binary, then `pika serve`): record and `caps.json` matched the backups,
status ready, the gateway reported the board usable, and chips 0-2 ran their rhythms again
(5.83, 6.80, 7.94 Hz). The window 1 restore (07:08:08) was the same, with rhythms of 14.49,
18.51 and 7.94 Hz. Window 1 ended on the temperature guard (57.4 C against a 53.0 C idle
baseline at 07:07:30, after the CLI had been rebuilt on the Pi in the window); window 2 peaked
at 56.4 C against 53.5 C. No throttling and no status-pin change at any of the 370 steps.

## Timing the filter output (crowpi2, 9 Dec 2026)

Goal: read a filter's output in time, not only its amplitude, with nothing but the Pi's IO5
inputs (the equivalent-time readout of the next-experiments list).

Probe (`muxP` in `examples/mux_probe.rs`): chip 0 over `4osc_comp`'s banks 00-02.
- CAB3: a synthesised 40 kHz oscillator.
- CAB4: FPAA1's GainBilinearComparator with FPAASonar's filter caps (Cin 12, Cint 185,
  Cout 12; corner 40 kHz at 4 MHz). Its FilterBilinear reads CAB3 (B29 = 1C), and so does
  its comparator (B6 = 08), on IO5N: the filter's input.
- CAB1: Okika's Comparator on CAB4's second op-amp (A17 = 1D), threshold C1 (bank 03
  byte 1) = 20, on IO5P: the filter's output.

The chip was prescaled to a 1 kHz CAB clock (SYS1 250, Clock0 16, then set back explicitly to
0/2). That put the oscillator at 9.51 Hz and the filter's corner at 10 Hz. Both pins were traced
by the sleep-based spaced sampler (`pika measure --trace`, 400 samples a period). Each pin's
high intervals, debounced over 3 samples, are in `filter_timing_fpaa0.csv`; the tests are in
`tests/filter_timing.rs`.

How the readout works:
- A high interval's midpoint is the crest of the waveform at any threshold. So the delay
  from IO5N's midpoint to the next IO5P midpoint is the filter's phase lag plus a fixed lag
  of the path.
- A threshold sweep reads the waveform itself. At a threshold L the output stays above L
  for a half-width h either side of its crest, so a sine A cos(theta) + offset gives
  L = offset + A cos(h). This is an equivalent-time readout: one level per burst, and a
  comparator plus a GPIO line as the ADC.

1. **Phase against Cint** (window 3). Cint (bank 09 byte 5) was set to 46, 92 and 255, each
   healed to 185, with three bursts of 20 periods per value:

   | Cint | tau at 1 kHz (model) | Lag, IO5N to IO5P | Shift from Cint 185 | `phase` shift |
   | --- | --- | --- | --- | --- |
   | 46 | 4.3 ms | 199.25 deg | -28.3 deg | -29.1 deg |
   | 92 | 8.2 ms | 210.46 deg | -17.1 deg | -17.6 deg |
   | 185 | 15.9 ms | 227.52 deg | 0 | 0 |
   | 255 | 21.8 ms | 236.13 deg | +8.6 deg | +8.8 deg |

   - Every burst stayed locked: the circular mean's resultant length was 1.000 over 18
     periods. Repeats and heals were within 0.3 deg of their mean.
   - `BilinearFilter::phase`, with no fitted parameter, matches the shifts within 0.8 deg (3 %).
   - What remains is a constant 184.2 deg (rms 0.4 deg): an inversion plus 4.2 deg, about 1.2
     CAB clock periods at 9.51 Hz. Inferred: the two comparators' paths differ by about a
     clock.
   - A tau 6 % shorter than the model's fits to 0.14 deg rms. That scale trades against the
     constant, so these data cannot separate the two.
2. **Threshold sweep** (window 4). C1 was set to 10, 20, 40, 60, 80, A0 and BD, with Cint at
   185, each value healed to 20, one burst of 12 periods each.
   - The half-width fell from 85.0 to 45.2 deg.
   - C1 = -8.8 + 278.5 cos(h) fits every threshold within 0.57 % of the amplitude, at levels
     from 0.09 to 0.71 of it. To that accuracy the filter's output is a sine.
   - The line misses the origin by 3 % of the amplitude. Inferred: a comparator or output
     offset.
   - The crest's phase moved 1.3 deg over the sweep, later at higher thresholds (227.5 to
     228.7 deg). Hypothesis: the comparator's delay grows as its overdrive falls.
   - The base threshold read the same lag as in window 3.
3. **Amplitude against Cint: not resolved.** Window 3's one low threshold (C1 = 20, duty
   0.45-0.46) gives amplitude ratios against Cint 185 of 1.21, 1.19 and 0.88 for Cint 46, 92
   and 255. `magnitude` gives 1.34, 1.24 and 0.84.
   - Near a duty of 0.5 that reading is very sensitive to the offset in item 2: 5 C1 units
     move it by 12 %, and the offset may move with Cint.
   - A two-threshold read per Cint would hold two bytes away from the design at once, which
     the one-byte rule did not allow.
   - So the filter's amplitude relation on slow clocks stays open, as with the LUT path's
     ratios on 7 Dec.
4. **The oscillator.** The synthesised 40 kHz codes in CAB3 read 40.17 kHz at 4 MHz but 9.51
   Hz at 1 kHz, 5.3 % slow. In window 2, Okika's 80 kHz codes in CAB3 ran 2.1 % slow at 1 kHz.
   So CAB3 oscillators drift on slow clocks (Hardware; cause open). Items 1-2 use the measured
   frequency, so the drift does not affect them.

Confidence:
- Hardware: the lag-against-Cint relation of `BilinearFilter::phase` near the corner on a
  1 kHz clock, and the sine readout.
- Inferred: the path constant and the offset.
- Open: amplitude against Cint.

What it gives AARNN:
- The filter's time constant can be set and then checked in time on the Pi.Ka itself. Here
  that was tau 4-22 ms with Cint 46-255 on a 1 kHz clock: a few to tens of milliseconds,
  the range of synaptic current decays.
- A comparator threshold sweep works as an equivalent-time ADC, at 0.6 % of the amplitude,
  for any on-chip node a comparator can reach (from CAB1 or CAB4).
- No circuit record was logged: no kernel is served better yet.

Board windows:
- **Window 3, 07:54:17-07:55:56 UTC.** It ended on the temperature guard after 14 bursts of
  20 periods: 57.4 C against 52.5 C, before the Cint 255 heal read. The clock was set back
  on exit with all status pins high.
- **Window 4, 08:16:18-08:17:47 UTC.** It used shorter bursts with a cool-down after each, and
  peaked at 56.0 C against 53.5 C.

Restore, both times:
- `pika heal` of the service's record with the production binary, then `pika serve`.
- The record and `caps.json` matched the backups. Status was ready and the gateway reported
  `board_usable 1`.
- Chips 0-2 ran their rhythms again: 8.04, 7.99 and 7.94 Hz after window 3; 8.33, 8.00 and
  7.96 Hz after window 4.
- Each time, one service `measure` sent just after the restart hit the client's 30 s
  timeout. A repeat answered (after window 3, chip 0 was checked by hand).
- No throttling and no status-pin change at any of the 26 steps.

## Two measured slots in pika serve (crowpi2, 9 Dec 2026)

Goal: let the AARNN FPAA pool use both measured outputs of every chip, so a Pi.Ka offers 8
measured rhythm slots instead of 4.

Software (branch `feat/pika-two-slots`):

- **The primary.** `routing::two_slot_primary` builds `two_oscillator_chip` (the `muxG`
  design above) on every chip: Okika's 150 kHz oscillator codes in CAB2, read by FPAA3's
  GainBilinearComparator in CAB1 on IO5P, and its 80 kHz codes in CAB3, read by FPAA1's
  GainBilinearComparator in CAB4 on IO5N. Banks 00-02 are each chip's `4osc_comp` banks with
  only the IO5N selector changed (bank 01 byte 13 = A4). The file is
  `tests/data/two_slot_primary.ahf` (`examples/two_slot_primary.rs` rebuilds it byte for byte;
  its chip 0 is the `muxG` file measured above).
- **The record.** `BoardState` keeps, per chip, which oscillator each IO5 pin carries
  (`routes`, from `ChipComposition::routed_paths`). The routes are recomputed on program,
  load and any non-capacitor change, so the fast rhythm path does not pay for them. A record
  saved before routes existed gains them on load.
- **The service.** `measure`, `band`, `rhythm`, `osc` and `calibrate` take the slot as `cab`
  or `pin` and check the two agree. Closed-loop operations measure the pin the CAB is routed
  to. Replies name the pin, and `status` lists the slots. Without `pin` or `cab` every
  operation behaves as before (CAB1, IO5P), so Okika `4osc` and older clients are unchanged.
  `calibrate` gained `pause_ms`, so the sampler rests between points.
- **The pool.** `aarnn-fpaa-orchestrator` hands out one measured slot per (chip, pin) instead
  of one per chip:
  - the lease table, gateway validation and the orchestrator's slot table all apply that rule;
  - `FpaaBoard::measure` takes the slot;
  - the gateway's `FPAA_GATEWAY_CABS=two-slot` names CAB2 on IO5P and CAB3 on IO5N;
  - the gateway refuses a reply that does not confirm a configured pin.

Procedure. Three windows, each with the same safety steps:

1. The service's record and `caps.json` were backed up, `pika-serve` was stopped, and the
   two-slot primary was programmed. This used a separate CLI build (cross-compiled for
   aarch64 outside the windows, `~/pika/an231-two-slots`) and a separate record
   (`~/two-slot-exp/board.json`).
2. A separate `pika serve` of that build ran on 127.0.0.1:7989, driven by a script. The
   script checked the status pins, throttling and the temperature after every step. A
   watcher thread killed the serve if the SoC passed the 4 C guard during an operation.
3. The serve was stopped by PID, and chip 0's clock was set back with the two `--clk` pokes.
4. Production was restored with the production binary's `pika heal`.

Every step is in `tests/data/sweeps/two_slot_steps_fpaa.csv` and every reading in
`two_slot_serve_fpaa.csv`. Window B's capacitor table is `two_slot_caps_fpaa0_cab3.json`.
The tests are in `tests/two_slots.rs`.

### Window A (11:26:13-11:28:08 UTC): eight slots through the service

| Check | Result | Evidence |
| --- | --- | --- |
| Slots | `status` listed 8: CAB2 on IO5P and CAB3 on IO5N of each chip | Hardware |
| Base readings | all IO5P 148.3-148.4 kHz, all IO5N 80.10-80.18 kHz | Hardware |
| Measure by pin or CAB | the reply named the pin and the CAB the record routes to it, and read that oscillator. One chip 1 IO5N reading was 3.9 % low, a chunk the scheduler interrupted. | Hardware |
| 16 open-loop retunes, 4 MHz clock (each slot of each chip to 100/120/80.13/148.4 kHz, all eight lines read after each) | each moved its own pin by 19-25 %, to within 1.2 % of the target. The chip's other pin stayed within 0.8 % of its last reading. Raw readings agree except two bursts that read all eight lines 1.4 % and 3.7 % low together; those are removed by dividing each burst by the median ratio of the six lines on the other chips. | Hardware; the common-mode correction is Inferred |
| Closed loop (`osc`, chip 2) | IO5N to 60 kHz in one pass (-0.13 %); IO5P to 130 kHz in two passes (-0.014 %); IO5N held 59.93 kHz meanwhile | Hardware |
| Rhythm clock (one `band` for chip 0: 362.8 Hz CAB clock, codes 74/149) | the second slot's band found the clock already set. IO5P held 6 Hz (5.987-6.007) while IO5N moved from 8 to 10 Hz. IO5N held while IO5P moved. | Hardware |
| IO5N open loop on that clock | 8 Hz read 7.22-7.26, 10 Hz read 9.25 (7.5-9.8 % slow); IO5P's 6 Hz within 0.3 % | Hardware |

The window ended on the temperature guard: one reading of 56.9 C against a 52.5 C baseline,
at 11:27:00, after six slow readings. The last step (IO5P to 5 Hz) did not run.

### Window B (11:49:19-11:54:08 UTC): a measured capacitor table for the IO5N oscillator

- **Calibration** (`{"op":"calibrate","chip":0,"pin":"N","step":2,"pause_ms":80}`, 4 MHz
  clock, measured on IO5N): 755 points (13 failed), 133.5 s. The base frequency drifted by up
  to 0.98 % during one byte's sweep (Hardware). The table is noisier than the 5 Dec CAB1
  table (step 1): for codes 128-255 the largest deviation from nominal is 4-17 % per byte
  here, 3-6 % there. Small integrator codes carry +4 to +10 units here and +3 to +6 there.
  Inferred: the excess is measurement scatter and drift, not the silicon.
- **Open loop at 4 MHz**: five held-out IO5N targets (52, 67, 91, 117 and 143 kHz), each
  read twice, before and after the table:

  | Model | Mean \|error\| | Max \|error\| |
  | --- | --- | --- |
  | Nominal | 0.96 % | 2.0 % |
  | Measured table | 1.04 % | 2.5 % |

  Every error is negative. At these frequencies the readings scatter by about 1 %, so the
  table brought no measurable gain (Hardware). IO5P was not disturbed by the sweep: 147.0 kHz
  before, 148.3 kHz after.
- **Same codes, rhythm clock**: the eight codes `[255 255 2 68 254 253 73 2]` on the
  362.8 Hz clock gave the results below. So the deficit belongs to the CAB3 oscillator on
  slow clocks, not to the codes (Hardware).

  | Slot | Window | Reading |
  | --- | --- | --- |
  | CAB2, IO5P | B | 7.991 Hz (-0.1 %) |
  | CAB3, IO5N | A | 7.22-7.26 Hz (-9.5 %) |

  The 4 MHz table does not remove it. With the table, IO5N read 7.18-7.20 at 8 Hz and 9.45
  at 10 Hz (Hardware). The table models capacitor mismatch, which holds at any clock, so this
  fits (Inferred).
- **Hypothesis.** A slow-clock loss in the CAB3 oscillator of this composition: leakage, or
  the CAB4 comparator's input loading it. The weakly regenerating codes of window 2 above
  showed the same direction.
- **End of window.** The watcher ended it at 57.9 C against a 53.0 C baseline (11:53:11),
  before the closed-loop step.

### Window C (12:15:26-12:17:02 UTC): the closed loop on the IO5N slot at a rhythm clock

The experimental record still held window B's CAB3 table, so the codes below come from it,
and it had no learned gain for the slot.

| Step | Result | Evidence |
| --- | --- | --- |
| `band` for IO5N, 4-12 Hz | 362.8 Hz clock (codes 74/149); the oscillator parked at 6.93 Hz | Hardware |
| `osc` to 8 Hz on IO5N, tolerance 1 % | pass 1 read 7.46 Hz (-6.7 %); pass 2 aimed at 8.57 Hz and read 8.06 Hz (+0.77 %), within tolerance | Hardware |
| Learned gain | none. Each pass read 6-7 % below the model's prediction for its own codes, and the service ignores an observation more than 5 % from the model as a bad reading (`OSC_CORRECTION_LIMIT_PPM`). The record kept no correction, and the next rhythms reported gain 1.00000. | Hardware (record and replies) |
| Open-loop rhythms afterwards | 10 Hz read 9.50 Hz (-5.0 %), 6 Hz 5.28 Hz (-12.1 %), 11 Hz 10.37 Hz (-5.8 %) | Hardware |
| Repeatability | the 10 Hz codes were window B's: 9.4975 Hz against 9.448-9.449 Hz 23 minutes earlier (+0.5 %) | Hardware |

So the closed loop brings an IO5N slot onto a slow target in two passes, but the service's
one learned gain per oscillator cannot stand in for it:

- the deficit is beyond the gain's plausibility limit (Hardware);
- it depends on the codes, not only on the slot (Inferred). At 8 Hz two code sets ran 6.7 %
  and 10.0-10.2 % slow (windows C and B, both chosen with the table), and 6 Hz ran 12 % slow
  where 10-11 Hz ran 5-6 % slow. A leak would hurt the slowest oscillations most
  (Hypothesis).

The experiment took 36 s. The temperature stayed within 2 C of the 53.0 C baseline (55.0 C
at most), and the window ended normally.

### Restores

After each window, `pika heal` with the production binary checked out:

- `board.json` and `caps.json` were byte-identical to the copies taken when the service
  stopped;
- the status pins and `ready` were good;
- the gateway reported `fpaa_gateway_board_usable 1`;
- chips 0-2 ran their rhythms again:

| Window | Restore done (UTC) | Chip 0 | Chip 1 | Chip 2 |
| --- | --- | --- | --- | --- |
| A | 11:28:08 | 10.35 Hz | 10.46 Hz | 8.44 Hz |
| B | 11:54:08 | 15.96 Hz | 8.29 Hz | 8.44 Hz |
| C | 12:17:02 | 15.96 Hz | 8.29 Hz | 8.44 Hz |

No throttling and no status-pin change occurred at any step. (The watcher's row in window B
has `false` in the pins column because it records the kill without reading the pins.) The
service ran 21 minutes between windows.

### What this means for the pool

- **Capacity** (Hardware for one board): with the two-slot primary a Pi.Ka gives 8 measured
  rhythm slots. Each is retuned and measured without disturbing the other slot of its chip.
- **Accuracy.** IO5P slots behave like the 4osc slots. IO5N slots are accurate at the 4 MHz
  clock, but open loop on a rhythm clock they run 5-12 % slow, by an amount that depends on
  the codes. The service's closed loop reaches the target in two passes, but learns no gain
  from it (window C). The orchestrator still receives the measured frequency, not the
  requested one, so the network gets the real rhythm. An IO5N slot on a rhythm clock misses
  the 2 % fidelity tolerance for circuit logs until one of two changes is made: each rhythm
  is set closed loop (the gateway sets rhythms open loop), or the CAB3 slow-clock loss is
  modelled.
- **Production** keeps Okika `4osc` until the owner switches the primary. Using 8 slots
  needs these changes:
  - this service build;
  - the two-slot primary as `/var/lib/pika/primary.ahf`;
  - `FPAA_GATEWAY_CABS=two-slot`;
  - new capacitor tables for CAB2 and CAB3. The production `caps.json` has CAB1's table,
    which no longer applies.

## Slower CAB clocks (crowpi2, 9 Dec 2026)

Goal: find out whether the FilterBilinear model of 7 Dec still holds below its 250 Hz floor,
on 125 Hz and 62.7 Hz CAB clocks. At Cout 1 and Cint 255 these give tau 2.04 s and 4.07 s.
AARNN kernels with tau 1.2-10 s (dendritic plateau, STP recovery, homeostasis) need such
clocks. The 7 Dec run stopped on its temperature guard before it got there.

### The sampler first

The 7 Dec run used a CLI build whose spaced sampler spun through every wait. That build
held a core for each burst and warmed the SoC 4 C. Since the LUT run later on 7 Dec,
`Gpio::sample_spaced` sleeps through any wait longer than 0.3 ms and spins only for the
last 0.2 ms before each read. Until now it had been checked on one oscillator at 4.9 Hz only
(above).

That sampler and its API are unchanged. Added for this run: `Gpio::sample_spaced_busy` and
`pika measure --spin`, which spin through every wait with the same read times. With them
the two samplers were compared on this probe in pairs, sleeping then spinning, in window 2:

| CAB clock, reads apart | Cint | Sleeping duty (bursts) | Spinning duty (bursts) | Difference |
| --- | --- | --- | --- | --- |
| 1 kHz, 625 us (25 periods of 10.04 Hz) | 185 | 0.2988 (4) | 0.2986 (4) | +0.0001 |
| | 46 | 0.3579 (2) | 0.3573 (2) | +0.0006 |
| | 92 | 0.3438 (2) | 0.3441 (2) | -0.0003 |
| | 255 | 0.2507 (2) | 0.2509 (2) | -0.0001 |
| 250 Hz, 997 us (`--expected-hz 2.51`, 20 periods) | 185 | 0.2979 (2) | 0.2981 (2) | -0.0002 |
| | 46 | 0.3566 (1) | 0.3574 (1) | -0.0008 |

- **Same readings.** Every difference is within the repeat scatter of the sets: readings of
  one configuration span up to 0.0018 in duty, typically 0.0006. Frequencies agree within
  0.06 %. Both samplers kept the schedule: each burst took its words x interval within
  0.025 %.
- **Less heat.** After a spinning burst the SoC read 56.4-57.9 C; after a sleeping one,
  54.5-56.9 C. At 125 Hz and 62.7 Hz the reads are 2.0 ms and 4.0 ms apart, so a burst
  sleeps about 90 % and 95 % of the time (an estimate; CPU time was not measured).
- **The 1 kHz check uses a wider spacing.** At 1 kHz `--expected-hz` spaces reads 249 us
  apart, below the 0.3 ms at which the sampler starts sleeping, so both samplers would
  spin. The 1 kHz pairs therefore used `--interval-us 625`.

### Procedure

Everything below used a separate CLI build with that change (`~/pika/an231-slowerclk` on
crowpi2) and a separate record (`~/slowerclk-exp/board.json`). The scripts, the full log
(`exp.log`) and the backups are in `~/slowerclk-exp`.

- **Setup.** The setup was the 7 Dec one: the 5 Dec probe primary
  (`~/routing-exp/G/PROBE.ahf`), band passes at gain 1, reference 0x98, and a 4 MHz
  baseline pass.
- **The oscillator, changed.** This CLI's `pika osc --cab 4` refuses the probe. Since the
  two-slot routes, the record knows that CAB4's oscillator reaches no IO5 pin directly (it is
  read through the band passes and CAB1's comparator). So the eight capacitor codes that
  `osc` chose on 7 Dec (`F2 F1 01 1E EC EC 1E 01`) were poked one at a time on the 4 MHz
  clock. The oscillator then read 40.18 kHz (7 Dec: 40.179 kHz). The 4 MHz baseline matched
  7 Dec's (duties 0.310/0.365/0.351/0.264 against 0.309/0.364/0.352/0.263).
- **Clocks.** The clock was lowered with one-byte WRITE_DATA_CLK pokes only:
  - SYS1 prescaler 250 with Clock0 16 (1 kHz), 64 (250 Hz), 128 (125 Hz) and 255
    (62.745 Hz).
  - Clock0 codes 128 and 255 had not been used before. The oscillator read 0.01003, 0.01003
    and 0.01001 of the expected clock at 250, 125 and 62.7 Hz, which confirms them.
  - Afterwards the clock was set back with two `--clk` pokes. The oscillator read 40.17 kHz.
- **Readings.** Each reading followed a one-byte poke of Cint (bank 03 byte 5) or Cout
  (byte 6). The script then waited 20 oscillator periods, at least 7.8 times the slowest tau:
  8 s at 250 Hz, 16 s at 125 Hz, 32 s at 62.7 Hz. Each reading was one sleeping spaced burst
  of 20 periods (16 at 62.7 Hz, 25 s each, so that three repeats fit the window). The sets
  were 7 Dec's:
  - A: Cint 46/92/255 against 185, at Cin = Cout = 12.
  - C: Cout 1/2/4/8 against 12, at Cin 12 and Cint 255.
  - Three repeats of each, unless noted otherwise.
- **Guards.** Every step logged the status pins, `vcgencmd get_throttled` and the SoC
  temperature. The script stopped at baseline + 6 C or 65 C, whichever is lower. A
  watcher checked the temperature every 2 s, logged it every 10 s, and would have killed a
  running burst by PID. A reading waited for a cool-down if the SoC was more than 3 C over
  the baseline. No reading could end after 40 minutes from the service stop.

Windows (UTC, from the service stop to the restore's end):

| Window | Time | Baseline / guard | What ran |
| --- | --- | --- | --- |
| 1 | 14:36:28-14:39:13 | 54.5 / 60.5 C | aborted during setup, see below |
| 2 | 14:43:13-15:13:57 | 55.0 / 61 C | sampler check at 1 kHz and 250 Hz; sets A and C at 250 Hz and 125 Hz |
| 3 | 15:16:31-15:51:18 | 53.0 / 59 C | set A at 250 Hz (one repeat, the anchor); sets C then A at 62.7 Hz |

Window 1 lost its oscillator retune. `osc` refused CAB4 (the setup had no check of its
result), so CAB4 kept the primary's 80 kHz codes against the 40 kHz reference, and the
comparator was static or nearly so. The run was stopped with the script's stop flag at
14:38:15, and the board was restored. Its 48 steps are in the steps file. Its 7 readings
and 21 sampler rows are kept in the data marked window 1, and none is used. The setup now
pokes the codes and checks that the oscillator reads 40.18 kHz.

The service ran 4 minutes between windows 1 and 2, and 2.5 minutes between windows 2 and 3.

### Results

| CAB clock (codes) | Oscillator | Set A tau | Set A peak ratio, measured / model (Cint 46, 92, 255) | Set C tau at Cout 1 | Set C peak ratio, measured / model (Cout 1, 2, 4, 8) | Reference level | SoC at the readings |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 4 MHz (window 2 baseline) | 40.18 kHz | 1.1-5.4 us | 1.366/1.367, 1.246/1.260, 0.832/0.835 | | | 1.779 | 54.0-56.0 C |
| 250 Hz (250, 64), window 2 | 2.507 Hz | 17-87 ms | 1.363/1.366, 1.259/1.259, 0.837/0.835 | 1.02 s | 1.266/1.262, 1.256/1.252, 1.217/1.220, 1.122/1.120 | 1.686 | 53.0-56.0 C |
| 125 Hz (250, 128), window 2 | 1.253 Hz | 35-174 ms | 1.363/1.366, 1.257/1.259, 0.836/0.835 | 2.04 s | 1.267/1.262, 1.254/1.253, 1.220/1.221, 1.122/1.120 | 1.684 | 53.5-55.5 C |
| 250 Hz (250, 64), window 3, one repeat | 2.507 Hz | 17-87 ms | 1.363/1.366, 1.259/1.259, 0.837/0.835 | | | 1.687 | 53.0-55.0 C |
| 62.7 Hz (250, 255), window 3 | 0.628 Hz | 69-347 ms | 1.363/1.365, 1.258/1.259, 0.837/0.835 | 4.07 s | 1.269/1.263, 1.256/1.253, 1.222/1.221, 1.123/1.120 | 1.675 | 52.5-55.0 C |

The reference level is the Cint 185 reference's peak / threshold (1 / cos(pi duty)), as on
7 Dec. The 4 MHz level comes from `pika sweep`'s chunked sampler and is not comparable with
the others.

- **Fit.** There are 24 comparisons on the prescaled clocks: mean error 0.21 %, max 0.51 %
  (62.7 Hz, Cout 1). Every one is within one comparator clock of duty quantisation.
  - The 14 below 250 Hz: mean 0.20 %, max 0.51 %.
  - The 6 with tau 1.02-4.07 s: mean 0.28 %.
  - The 9 with tau 5-100 ms: mean 0.18 %, max 0.28 %.
- **The 250 Hz points repeat 7 Dec.** The 7 Dec ratios were 1.362, 1.256, 0.836 and
  1.265, 1.257, 1.219, 1.120, with level 1.687. Window 3's 250 Hz level is within 0.02 % of
  window 2's, so both windows ran at the same operating point.
- **No reading dropped on the prescaled clocks.** No reading was more than 1 % off its
  clock's median frequency, and every burst gave a whole-period duty. At 4 MHz one chunked
  baseline reading in window 3 (Cint 92, 39.56 kHz) was 1.5 % low, a chunk the scheduler
  interrupted. It is dropped as on 7 Dec. Window 1's readings are not used (above).
- **The oscillator slows a little.** Against its 4 MHz fraction of the clock (0.010044) it
  ran 0.15 %, 0.19 % and 0.35 % slower at 250, 125 and 62.7 Hz. The CLI prints the
  frequency to 0.001 Hz, which is 0.16 % at 0.628 Hz; all 34 readings at 62.7 Hz read
  0.628 Hz.
- **A small slow-clock effect shows in the level.** Against its window's 250 Hz value, the
  reference level was 0.16 ± 0.13 % lower at 125 Hz (not resolved) and 0.68 ± 0.13 % lower
  at 62.7 Hz (resolved).
  - On 7 Dec the levels from 51.3 kHz to 250 Hz stayed within 0.6 %.
  - Read as a leak across the filter's integrator (an extra Cout-equivalent capacitor
    G / f_clk, as on 7 Dec), the two falls give G = 9 ± 8 and 13 ± 2.5 Cout units x Hz.
    The model's level slope here is -4.3 % per unit of Cout.
  - G = 13 is 0.05, 0.10 and 0.21 units of Cout at 250, 125 and 62.7 Hz.
  - The same G also accounts for set C's small Cout 1 excess. At 62.7 Hz the Cout 1
    residual moves from +0.49 % to -0.01 %, and the rms of set C's residuals from 0.30 % to
    0.16 % (0.22 % to 0.14 % at 125 Hz).
  - Inferred, not shown. The oscillator's amplitude, the band passes or the comparator
    reference could move the level too, and the oscillator did slow slightly.
  - **Timed since: not a leak of this size.** The filter's phase at Cout 1-2 gives
    G = 2 ± 2 Cout units x Hz ("The slow-clock leak, timed", below). The points below about
    what G = 13 would mean are kept as the reasoning that led there.
- **What the leak would mean.** tau scales about as Cout / (Cout + G / f_clk).
  - At Cout 12 that is a 0.4-1.7 % shorter tau from 250 to 62.7 Hz.
  - At Cout 1 it is about 5 %, 10 % and 17 % shorter at 250, 125 and 62.7 Hz. That is
    tau about 0.97, 1.85 and 3.4 s where the model gives 1.02, 2.04 and 4.07 s.
  - The peak ratios cannot show this, because at Cout 1 the signal is 16 times above the
    corner.
  - So the ratio law holds to 62.7 Hz. For tau beyond 1 s set by Cout 1-2, these data
    bound tau only to within about 20 % at 62.7 Hz, until it is timed directly. The phase
    readout of 9 Dec, or a step response, could do that.
- **What this does and does not show.** As on 7 Dec, the oscillator, the band passes and the
  comparator slow with the filter. So every point is at the same signal frequency relative
  to the clock (0.01). The corners were moved past the signal with the capacitors, not swept
  in frequency at a fixed clock. Only chip 0 was measured, at one SoC temperature (52.5-56 C)
  and one board temperature.
- **No update stall.** All 265 logged steps kept CFGFLG_B, ACTIVATE and ERR_B high,
  including one-byte capacitor pokes on the 62.7 Hz clock. The 7 Dec rule held: no
  multi-byte oscillator code set was sent on a prescaled clock.
- **Temperature.** There was no throttling at any step, and no reading waited for a
  cool-down in windows 2 and 3. Window 1 waited twice, after spinning bursts.
  - Window 3 used only sleeping bursts: 33 readings of 25 s at 62.7 Hz, 14 minutes of
    sampling. The SoC stayed at 52.5-55.5 C against a 53.0 C baseline.
  - Window 2's peak, 59.4 C, came during the spinning half of the sampler check (guard
    61 C). During its sets the SoC read 53.0-56.0 C.

Restore, after each window:

- the clock set back with two `--clk` pokes (windows 2 and 3);
- `pika heal` of the service's record with the production binary (445 B primary plus
  68 B of live frames, 134-138 ms);
- `pika serve` started.

| Window | Restore done (UTC) | Chip 0 | Chip 1 | Chip 2 | Chip 3 |
| --- | --- | --- | --- | --- | --- |
| before window 1 | (14:32, service running) | 15.94 Hz | 8.28 Hz | 8.44 Hz | |
| 1 | 14:39:13 | 15.96 Hz | 8.29 Hz | 8.44 Hz | 488 kHz |
| 2 | 15:13:57 | 15.96 Hz | 8.29 Hz | 8.44 Hz | 490 kHz |
| 3 | 15:51:18 | 15.96 Hz | 8.29 Hz | 8.44 Hz | 486 kHz |

Each time:

- `board.json` and `caps.json` were byte-identical to the timestamped backups taken before
  the stop, before and after the heal;
- status was ready with the pins high (`updates_applied` 1526, as before);
- the gateway reported `fpaa_gateway_board_usable 1`.

Data:

- `tests/data/sweeps/bilinear_slower_fpaa0.csv`: every reading, with its window, time and
  SoC temperature.
- `spaced_sampler_ab_fpaa0.csv`: every sampler pair.
- `slower_clock_steps_fpaa0.csv`: every logged step.
- `slower_clock_temps_fpaa0.csv`: the watcher's trace.

The tests are in `tests/slower_clocks.rs`.

## The slow-clock leak, timed (crowpi2, 9 Dec 2026)

Goal: decide whether the 62.7 Hz level fall above is a leak across the filter's integrator.
At about 13 Cout units x Hz, such a leak would make tau at Cout 1 about 17 % shorter on
62.7 Hz. This time the filter's response was timed instead of reading peak ratios.

### Method

The readout of "Timing the filter output":
- FPAA1's FilterBilinear in CAB4 reads an oscillator.
- Comparator 4 (IO5N) reads the oscillator.
- Okika's comparator in CAB1 (A17 = 1D, IO5P) reads the filter's output.
- The sleeping sampler traces both pins at 400 reads a period.

At one clock both pins' paths are the same for every filter setting. So lag(setting) -
lag(C) is the filter alone, and `BilinearFilter::phase` predicts it with no fitted
parameter. Two thresholds (C1 = 20 and A0) give the output's amplitude, as
L = offset + A cos h.

A leak of G Cout units x Hz adds x = G / f_clk to Cout, whatever Cint is. Its share of tau
is x / Cout, so it matters only at a small Cout. At the input's frequency (0.01 of the
clock), the phase shows it best when the filter's corner sits at the input. Cint 255 with
Cout 1 has tau 4.07 s on 62.7 Hz but sits 15 times above its corner, where the phase moves
only 1.2 degrees per unit of x. So the leak was read with Cout 1 and 2 at the corner (A and
M), against the design (C) as the control, and the slow setting itself (B) was read too:

| Setting | Cin / Cint / Cout | tau on 62.7 Hz | lag - lag(C), model | Move per unit of leak | Move for G = 13 on 1000 / 250 / 125 / 62.7 Hz |
| --- | --- | --- | --- | --- | --- |
| C (design) | 12 / 185 / 12 | 0.25 s | 0 | (control) | |
| A | 1 / 16 / 1 | 0.26 s | 1.03 deg | -25.4 deg | -0.3 / -1.3 / -2.5 / -4.7 deg |
| M | 2 / 32 / 2 | 0.26 s | 1.03 deg | -11.6 deg | -0.15 / -0.6 / -1.2 / -2.3 deg |
| B | 12 / 255 / 1 | 4.07 s | 41.4 deg | -1.2 deg | -0.02 / -0.06 / -0.13 / -0.26 deg |

### Procedure

The board procedure was the same as above:
- `pika serve` stopped after timestamped backups of its record and `caps.json`;
- a separate CLI build and record;
- a watcher on min(baseline + 6, 65) C (60.5 C both times);
- the SoC temperature logged before and after every burst.

The design was programmed at 4 MHz, then prescaled with one-byte `--clk` pokes (SYS1 250,
then Clock0). Each clock ran as follows:
- Each setting was poked in one byte at a time (bank 09 bytes 7, 5, 6), never raising the
  DC gain on the way.
- The script waited 7 time constants and two periods.
- It read C1 = 20 then A0, two bursts each, then healed C1 to 20.

A setting held up to three CAB4 capacitor bytes and C1 off the design at once. All of
them are decoded capacitor bytes.

- **Window 4 (16:16:02-16:27:54 UTC), `muxP`: the input oscillator in CAB3.**
  - On 1 kHz the input ran 6 % slow (0.00944 of the clock against 0.01004 at 4 MHz). Every
    setting was read there.
  - On 62.7 Hz and 125 Hz the oscillator stopped: IO5N held high and IO5P low for all 32
    bursts.
  - On 250 Hz it ran at 0.0053 of the clock, with two IO5N pulses per output period. That is
    not the model's input.
  - The window was ended there with the stop flag, after 11 minutes.
- **Window 5 (16:43:33-17:07:57 UTC, after 15.6 minutes of service), `leakQ40`.**
  - This variant uses the same oscillator codes in CAB2 (`examples/leak_probe.rs`): the
    filter reads them with B29 = 18 and the comparator with B6 = 40.
  - A scan (`scan.sh`) checked first that the input runs on 62.7 Hz: IO5N gave 0.62 Hz
    after 7 s.
  - The clocks then ran 1 kHz, 62.7 Hz, 125 Hz, 250 Hz and 62.7 Hz again.
  - The input stayed within 0.4 % of its 4 MHz ratio on every clock: 0.01004, 0.01003,
    0.01002 and 0.01001 at 1000, 250, 125 and 62.7 Hz. CAB4's oscillator gave the same
    ratios on 9 Dec (0.010039 to 0.010009).

The second 62.7 Hz pass reused the first pass's trace names. The first pass's traces were
overwritten after they had been analysed. Its values below are quoted from that analysis;
they are not in the data or the tests.

### Results

lag(setting) - lag(C), measured / model (degrees), with the mean of the two thresholds.
The amplitude ratio to C is shown against the model:

| Clock, window | A | M | B | A, M, B amplitude vs model | SoC |
| --- | --- | --- | --- | --- | --- |
| 1000 Hz, w4 (CAB3 input) | 1.21 / 1.03 | 1.32 / 1.03 | 42.31 / 42.83 | -0.1, 0.0, +1.0 % | 54.5-59.4 C |
| 1000 Hz, w5 | 0.89 / 1.03 | 0.97 / 1.03 | 41.63 / 41.33 | +0.7, +0.2, +0.8 % | 54.0-59.4 C |
| 250 Hz, w5 | 1.10 / 1.03 | 1.16 / 1.03 | 41.57 / 41.35 | +0.6, +0.1, +0.9 % | 53.5-56.4 C |
| 125 Hz, w5 | 0.86 / 1.03 | 0.97 / 1.03 | 41.51 / 41.37 | +0.3, +0.1, +0.2 % | 54.0-56.0 C |
| 62.7 Hz, w5 second pass | 0.11 / 1.03 | 1.17 / 1.03 | 41.51 / 41.42 | +4.7, +2.3, +3.3 % | 53.0-55.5 C |
| 62.7 Hz, w5 first pass (traces lost) | 1.45 / 1.03 | 0.35 / 1.03 | 41.65 / 41.42 | -4.3, -2.7, -0.8 % | 53.5-55.5 C |

- **No leak like an extra Cout.** The leak was fitted from the 20 A and M comparisons on
  the committed data, as residual = (move per unit) x (p + G / f_clk), with a
  clock-independent parasitic p per setting.
  - The fit gives G = 2.0 ± 0.7 Cout units x Hz (A alone 2.5 ± 0.5, M alone 0.1 ± 2.1),
    with p = -0.004 and -0.020 units and a residual rms of 0.35 deg.
  - With the first 62.7 Hz pass added, G = 1.0 ± 0.8.
  - Taken together, G = 2 ± 2 Cout units x Hz (Hardware), at 125-1000 Hz and on 62.7 Hz.
  - The 13 derived from the level fall is excluded. A would have moved -4.7 deg on 62.7 Hz;
    it moved -0.9 and +0.4 deg in the two passes, and under 0.2 deg on 125 and 250 Hz.
- **What it means for tau and gain.** tau scales by Cout / (Cout + G / f_clk), and DC gain
  by the same factor.
  - At Cint 255 and Cout 1, tau is within 3 ± 3 % of the model on 62.7 Hz (4.07 s; about
    3.95 s at G = 2), 1.6 % on 125 Hz and 0.8 % on 250 Hz.
  - In general, the share is about G tau / Cint: 0.8 % per second of tau (under 1.6 %/s),
    not the 5 %/s the derived value gave.
  - B's own lag stayed within +0.3 deg of the model on every clock of window 5. That bounds
    its x only to about ±0.25 units, but it is consistent.
- **The model's gain law holds on dithered clocks.** On 125-1000 Hz, A's and M's
  amplitudes against C were within 0.7 % of the model, and B's within 1.0 %.
- **62.7 Hz is limited by the readout, not the filter.** On 62.7 Hz the input ran at
  0.010009 of the clock. Over a 12-period burst its edges moved by only about one CAB clock
  (3.6 deg of the signal), so each burst's crests and widths stay quantised to the clock.
  - On 125, 250 and 1000 Hz the edges slip by 4, 9 and 8 clocks per burst, so the
    quantisation averages out there.
  - Hence on 62.7 Hz a pass moves by up to 1.7 deg in lag and ±5 % in amplitude, with
    opposite signs in the two passes. For A and M the two passes' mean is within 0.3 % of
    the model's amplitude ratio.
  - Inferred: the 9 Dec level fall may be this quantisation too. Its input ran at the same
    0.010009 of the clock, with about 3 clocks of slip over 32 periods. That run's filter was
    in CAB1, read through two band passes, and was not re-measured here.
- **Output offsets (open).** The fitted output offset of the Cout 1 settings grew on slower
  clocks. A's went from -0.3 to -2.2 to -4.2 C1 units at 1000, 250 and 125 Hz (1.6 % of the
  amplitude at 125 Hz). B's went the other way, from +1.4 to +3.4 to +5.9. M's and C's
  stayed within ±0.5.
  - A leak current into the integrator would move A and B alike (both Cout 1) and M by half,
    so this is not that.
  - Two thresholds give no check on the offset.
- **CAB3's oscillator on slow clocks.** The synthesised 40 kHz codes ran within 0.4 % of
  their ratio down to 62.7 Hz in CAB2 (here) and CAB4 (9 Dec). In CAB3 they ran 6 % slow on
  1 kHz, off-model on 250 Hz, and stopped on 125 and 62.7 Hz.
  - With the two-slot composition's CAB3 loss on 362.8 Hz (above), CAB3 of chip 0 is the
    outlier.
  - The codes' amplitude-control bytes are 1, so the oscillator has little margin.
  - Hypotheses: a larger leak in CAB3, or loading.
  - Practical rule (Hardware, chip 0): put a slow-clock oscillator in CAB2 or CAB4.
- **Temperature.** Each burst logged the SoC: 53.0-59.4 C, with the guard at 60.5 C.
  - The slow-clock blocks ran at 53.0-56.4 C, against a 54.5 C baseline both times. The
    spinning 1 kHz bursts were the warm ones (up to 59.4 C), even with 3 s pauses in window 5.
  - No temperature dependence could be resolved, because the range is narrow and the FPAA
    has no sensor.
  - Junction leakage roughly doubles every 8-10 C. So on a board 20 C warmer, G could reach
    about 4 times this bound (Inferred, not measured).
- **No update stall.** All 177 logged steps kept CFGFLG_B, ACTIVATE and ERR_B high, with
  throttling 0x0.

Restore, after each window: the clock was set back with two `--clk` pokes, then `pika
heal` with the production binary, then `pika serve` started.

| Window | Restore done (UTC) | Chip 0 | Chip 1 | Chip 2 | Chip 3 |
| --- | --- | --- | --- | --- | --- |
| 4 | 16:27:54 | 15.96 Hz | 8.29 Hz | 8.44 Hz | 490 kHz |
| 5 | 17:07:57 | 15.96 Hz | 8.29 Hz | 8.44 Hz | 490 kHz (17:14) |

Each time:
- `board.json` and `caps.json` were byte-identical to the backups;
- status was ready (`updates_applied` 1526);
- the gateway reported the board usable.

Data:
- `tests/data/sweeps/leak_bursts_fpaa0.csv`: every burst, with its setting, threshold,
  clock, time and SoC temperature.
- `leak_edges_fpaa0.csv`: each pin's high intervals, debounced over 3 reads.
- `leak_steps_fpaa0.csv`: every logged step.
- `leak_temps_fpaa0.csv`: the watcher's trace.

The tests are in `tests/leak_timing.rs`. `BilinearFilter::{phase,magnitude,tau_s,gain}_leaky`
take an extra Cout.

## What is still unknown

- The meaning of the switch bytes inside a layout. New CAM combinations (SumFilter,
  Integrator, Multiplier, Hold, DelayLine and others) cannot be built until a public design
  shows them or the four-byte switch groups are understood.
- A general input-select formula. Only the pairs in the input-select table are known (most
  now checked on hardware); CAB2 and CAB3 have no comparator layout placed and probed yet, and
  each port's codes were mapped in one placement only.
- The IO routing in bank 02 bytes 0-8 and most of bank 01, so an external input or an
  analogue output cannot be routed to a new place.
- Bank 00 bytes 11-16.
- On the Pi.Ka, a kernel has no analogue input (the Pi only reads IO5P/IO5N), so any
  hardware kernel must take its input from an on-chip source (the LUT through
  PeriodicWave, an oscillator, or a reference changed by reconfiguration), and its output
  must reach IO5 through a comparator (CAB1 or CAB4 shown, on either pin since 9 Dec; codes
  2 and 3 untried).
- The filter's amplitude against Cint on slow clocks. Its phase follows the model (9 Dec,
  windows 3-4). Its amplitude read at one threshold does not (-9 to +4 %), and the LUT
  path's Cint/Cout ratios deviated up to 17 % on 7 Dec. The response to a LUT step or spike
  has not been timed yet.
- Why a live byte-by-byte build of the probe stayed silent where the same bytes as a
  primary work.
- The FilterBilinear frequency response at a fixed slow clock: the probe's oscillator and
  band passes share the filter's clock, so the slow-clock runs compared it at one signal
  frequency (0.01 of the clock) only, and not below 62.7 Hz.
- What made the chain's level fall 0.68 % at 62.7 Hz (9 Dec). It is not a leak across
  CAB4's integrator (G = 2 ± 2 Cout units x Hz, timed). It may be the 62.7 Hz readout's clock
  quantisation, or something in CAB1's filter or the band passes; CAB1 was not timed.
- How the leak depends on temperature, on the chip and on CAB1-3. Only CAB4 of chip 0 was
  timed, at a SoC temperature of 53-56 C, and the FPAA has no sensor.
- Why the Cout 1 settings' output offset grows on slower clocks (A and B in opposite
  directions, about 1.6 % of the amplitude at 125 Hz).
- Why chip 0's CAB3 oscillator fails on slow clocks while CAB2 and CAB4 with the same codes
  hold to 62.7 Hz. It runs 5-12 % slow on a 362.8 Hz clock and 6 % slow on 1 kHz, runs
  off-model on 250 Hz and stops on 125 Hz and 62.7 Hz. How this depends on the codes is also
  open. Leakage, or loading by CAB4's comparator, are hypotheses.

## Next experiments

1. **Slow-clock frequency response and 2 s leaks.** Done for tau 5 ms-4 s at one signal
   frequency, down to a 62.7 Hz clock (7 and 9 Dec, above), with the sleeping sampler
   checked against the spinning one. Still open:
   - (a) retune the oscillator to 80 and 120 kHz at 4 MHz (as on 5 Dec, references 0x30
     and 0x10), then prescale, to compare at 0.02 and 0.03 of a slow clock;
   - (b) done the same evening ("The slow-clock leak, timed"): the phase at Cout 1-2 on
     1 kHz-62.7 Hz gives G = 2 ± 2 Cout units x Hz, not 13. To tighten it, retune the
     input away from 0.0100 of the clock (e.g. 0.0102), so that its edges dither on 62.7 Hz,
     and repeat at a warmer board;
   - (c) the service's slow measurements (5-12 Hz) still spin a core: they read 2000
     samples per period, under 0.3 ms apart, below the sampler's sleep threshold. Windows A
     and B of the two-slot run ended on the 4 C guard after 6-8 slow readings.
2. **A spike input.** Found: the LUT reaches the filter (FPAA1's B29 = 1A; the comparator
   reads the chain's end through B6 = 08), and a comparator in CAB1 reads CAB4's filter output
   directly (A17 = 1D, 9 Dec). The equivalent-time readout works on a sine (9 Dec, windows
   3-4: phase within 0.8 deg of the model, waveform within 0.6 % of its amplitude). Open:
   - a LUT step or spike through the filter, read the same way;
   - amplitude against Cint with two thresholds per Cint. The leak run of 9 Dec evening read
     two thresholds per setting, with up to three capacitor bytes and C1 off the design at
     once, and no step lost the configuration. Its gain law held within 0.7 % at Cout 1-12
     ("The slow-clock leak, timed"), but Cint 46-255 at a fixed Cout has not been read this
     way;
   - a model of the LUT path (why its ratios deviate);
   - a spike train written as LUT data and tracked against the Runner's synaptic kernel.
3. **Two measured oscillators per chip.** Done on hardware (9 Dec, above). The service,
   pool and lease support for IO5N slots and a two-slot primary followed ("Two measured
   slots in pika serve"). Open:
   - the IO5N (CAB3) oscillator's slow-clock loss: measure it across codes and clocks to
     model it, or set IO5N rhythms closed loop. On 9 Dec evening the same codes stopped in
     CAB3 on 125 Hz and 62.7 Hz but held within 0.4 % in CAB2 ("The slow-clock leak,
     timed"). The two-slot layout needs oscillators in both CAB2 and CAB3, so its CAB3 slot
     is the weak one on slow clocks;
   - a CAB2 table and a step-1 CAB3 table before production switches to the two-slot
     primary.
4. **More public designs**, particularly any exported `.ahf` with SumFilter, Integrator or
   Multiplier CAMs under a clear licence.
