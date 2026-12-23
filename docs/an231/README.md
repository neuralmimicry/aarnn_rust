# AN231E04 configuration and the Okika Pi.Ka

This page records how AARNN programs and reconfigures the four AN231E04 FPAAs on an
Okika Pi.Ka HAT, what was verified on hardware (crowpi2, Raspberry Pi 4B, 5 Dec 2026),
and what is still unknown. The code is `crates/aarnn-an231`; its `pika` binary is the
command-line front end.

## Status

| Capability | State |
| --- | --- |
| Parse and re-emit `.ahf` configuration files | Done. All five Okika samples re-serialise byte for byte. |
| Primary configuration of all four chips from Rust | Verified on hardware: 445 bytes in 0.94 ms at 4 MHz SPI, ACTIVATE and ERR_B high. |
| Live reconfiguration (update frames, no reset) | Verified on hardware: a 16-byte frame retunes one chip's oscillator from 79 kHz to 141 kHz and back while the others keep running. |
| Host record of chip contents (no readback on the board) | Done (`BoardState`, persisted JSON, including the primary stream). |
| Self-healing | Verified on hardware: after a RESET_B pulse (simulated brown-out) `pika heal`, or `pika serve` on its own within one check interval, re-programs the primary and replays the live changes in 132 ms. |
| Real-time service | `pika serve` owns the board and answers JSON requests on 127.0.0.1:7979 (status, measure, state, osc, program, heal). |
| Frequency measurement on the IO5 lines | About 14 MS/s GPIO sampling, median over separately timed chunks: repeatable to 0.03 %. |
| Sine oscillator CAM | Decoded from hardware sweeps (see "Sine oscillator"); `pika osc` tunes it live, closed loop, 500 Hz-300 kHz within 0.3 %. |
| Clock0 divider | Decoded: bank 00 byte 7 = divisor / 2 (write with WRITE_DATA_CLK). |
| System prescaler | Decoded: bank 00 byte 9 divides ACLK by 2 x value (0 = none). With Clock0 the CAB clock spans 61 Hz-8 MHz, so one oscillator tunes live from 1 Hz to 400 kHz. |
| Other CAMs (gain, filters, biquads, comparator, LUT) | FilterBilinear, GainInv, FilterBiquad and PeriodicWave models from Okika's generated FPAASonar code reproduce its capacitor codes and LUT exactly ([routing.md](routing.md)); hardware checks there. On 9 Dec, measured on crowpi2: the FilterBiquad band pass and its low pass, the FilterBilinear's lag against Cint on a 1 kHz clock, and a threshold-sweep readout of the filter's waveform. |
| Routing and IO-cell bits (banks 00-02) | Partly decoded from public exports ([routing.md](routing.md)): bank 00 clock fields, CAB clock select, the eight CAB switch layouts in public designs and their input-select codes (most comparator and filter inputs mapped on hardware on 9 Dec), the IO5 output selectors. Two comparators per chip, one per IO5 pin, read two oscillators at once (8 measured per board, 9 Dec). IO-cell routing in banks 01-02 is still opaque. |

## Using the tool

On the Pi (build with `cargo build --release --features pika` inside the crate):

```bash
pika program design.ahf                    # reset + primary configuration of all chips, writes the state file
pika measure                               # frequency on each FPAA's IO5P/IO5N
pika plan --chip 0 other.ahf --target-chip 1   # print the update frame, no hardware access
pika update --chip 0 other.ahf --target-chip 1 # send it, check ERR_B/ACTIVATE, record it
                                               # (IO/routing banks 01-02 need --allow-routing)
pika status
pika osc --chip 0 --freq 5000 --allow-clock   # synthesise, send live, measure, correct
pika sweep --chip 0 --bank 3 --byte 3          # step one CAB byte live and restore it
pika poke --chip 0 --bank 3 --byte 3 --value 0x40   # one byte (CAB banks; bank 00 needs --experimental)
pika latency --chip 0 design.ahf --spi-hz 32000000  # time a live update
pika heal                                      # re-program + replay after a lost configuration
pika slots                                     # which oscillator each IO5 pin carries (record only)
pika serve                                     # long-running owner of the board (JSON on 127.0.0.1:7979)
```

`pika serve` takes one JSON request per line, one per connection, for example
`{"op":"osc","chip":2,"freq":33000,"allow_clock":true}` or `{"op":"status"}`. Every
`--check-ms` it reads the status pins and heals the board (at most every 30 s) when the
chips are no longer configured and clocked, or when the record is marked `needs_heal`. It
listens on loopback only and has no authentication; put it behind the bridge or another
local client, not on the network. Requests are bounded (one line of at most 4 KiB within
2 s; at most 10 tuning passes); `program` reads only regular files of at most 1 MiB in
the state file's directory (`/var/lib/pika` under the swarmhpc role).

**Slots and pins.** A slot is an oscillator CAB the service can measure. The record keeps,
per chip, which oscillator each IO5 pin carries (`routes`, from
`routing::ChipComposition::routed_paths`, recomputed when a non-capacitor byte changes);
`status` lists them as `slots` (`{chip, pin, cab, comparator_cab, relay_cab}`). With Okika
`4osc` there are no routes and CAB1 is read on IO5P, as before. With the two-slot primary
(`routing::two_slot_primary`, `tests/data/two_slot_primary.ahf`, built by
`cargo run --example two_slot_primary -- OUT.ahf`) each chip has CAB2 on IO5P and CAB3 on
IO5N, eight slots per board. `measure`, `band`, `rhythm`, `osc` and `calibrate` take the
slot as `"cab"` or `"pin"` (`"p"`/`"n"`); without either they act on CAB1 / IO5P as before,
and a `measure` without a chip still reads every line. Replies name the pin they read, so
a client can tell a service older than pins (which ignores the fields and reads IO5P).

Every process that touches the board, including `fpaa/okika/common/pika_loader.py`,
takes the lock `/run/lock/aarnn-an231-pika.lock` before reading the record, so the CLI's
hardware commands report the board busy while `pika serve` runs: use its API instead
(the aer_fabric_bridge and the engine's FPAA probe do).

Live updates take effect within one output period: about 25 us host-to-effect at 32 MHz
SPI (75 us at 4 MHz).

Off the Pi (no feature needed): `pika parse`, `pika dump`, `pika diff`.

The state file (default `~/.local/state/aarnn-an231/board.json`) is the only record of
what the chips hold, because the Pi.Ka does not connect MISO: nothing can be read back.
`pika program` creates it; `pika update` changes it only after the board accepts an update.
A live update between two designs writes the old design's leftover bytes back to their
reset value (0), as a primary configuration would find them. An update that is rejected
or fails part way marks the record `needs_heal`: live updates are then refused until
`pika heal` (or the service) re-programs the primary and replays the recorded changes.
Saves are fsynced and atomic.

## Configuration stream

From the Anadigm AN231E04 user manual UM000231-U001 (pp. 20-28, repeated in Okika's
AN231E04UM-G) and Okika's Pi.Ka Quick Start, confirmed by parsing Okika's exports.

Primary configuration, per chip in the chain:

```
00 x5            null header (40 clocks finish the internal reset)
D5               sync
B7 20 01 00      AN231E04 device ID (a chip ignores frames with another ID)
ADDR1            logical address, 1..n along the chain (not FF)
CONTROL          b7 END_EXECUTE, b6 PULLUPS, b5 "1"/ResetAll, b4 SAFD,
                 b2:0 WRITE (000 data, 001 data + clock dividers, 111 soft reset)
blocks
00               8 clocks to finish; also the separator before the next chip
```

Update (dynamic reconfiguration) frame, sent to a configured chip without a reset:

```
D5, ADDR (FF = every chip), CONTROL (0x80: END_EXECUTE), blocks, 00
```

A device ID inside an update frame is an error.

Block:

```
1 | DATA_FOLLOWS | CRC_EN | BYTE[4:0]
BANK
COUNT            0 means 256
DATA x COUNT     written linearly from BANK * 32 + BYTE (blocks may cross banks)
2A               or two CRC16-CCITT bytes when CRC_EN (initial value undocumented)
```

Memory map (banks are 32 bytes):

| Bank | Contents |
| --- | --- |
| 00 | clock dividers and power |
| 01 | LUT and IO control |
| 02 | IO and routing |
| 03/04, 05/06, 07/08, 09/0A | CAB1..CAB4, banks A and B |
| 10-17 | 256-byte look-up table |
| 0B-0F, 18-FF | factory reserved (the crate refuses to write them) |

Reset zeroes the shadow SRAM (except the LUT), so a primary frame only carries bytes
that need ones. A device-ID mismatch can put the chip under "high stress conditions";
the crate therefore only builds frames from parsed, validated blocks.

## The Pi.Ka board

Pin map (BCM numbering; Okika Quick Start pp. 2-4 and the Rev 4 schematic):

| GPIO | Signal | Notes |
| --- | --- | --- |
| 26 | RESET_B | Must be driven high. On the board tested, the pin follows the Pi's own pull; floating means reset. |
| 23 | CFGFLG_B | open drain, shared |
| 24 | ACTIVATE | open drain, shared (wired-AND) |
| 25 | ERR_B | open drain, shared; low until ACLK runs, and on any configuration error |
| 14 | LCL_ACLK_EN | 16 MHz oscillator enable (this is UART TXD; keep the UART off) |
| 5 / 6 | ACLK_SEL0 / SEL1 | 00 on-board 16 MHz, 01 previous board (J11), 10 TP1, 11 Pi GPCLK0 on GPIO4 |
| 4 | ACLK_REF | GPCLK0, used only with SEL = 11 |
| 8 | CE0 | jumpered to every chip's CS2_B; driven as a GPIO and held low for a whole stream |
| 10 / 11 | MOSI / SCLK | SPI0, mode 0, MSB first; MISO is not connected |
| 16/17, 18/19, 20/21, 12/13 | FPAA0..3 IO5P/IO5N | analogue outputs readable as GPIO levels |

The four chips share SCLK, SI, CS2_B, RESET_B, CFGFLG_B, ACTIVATE and ERR_B; CS1_B is
daisy-chained through each chip's LCC_B, so one stream configures FPAA0..FPAA3 in turn.

Pins must stay driven after programming: Okika's example and our old loader called
`GPIO.cleanup()`, which on this board stops ACLK and resets the chips.

## Parameters

Okika's `4osc` sample (four sine oscillators) differs between chips only in CAB1 bank A
bytes 0-7, the oscillator's capacitor codes:

| Chip | Design frequency | Bank 03 bytes 0-7 | Measured |
| --- | --- | --- | --- |
| FPAA0 | 80 kHz | EF EE 02 3C EA EA 3B 02 | 78.8 kHz |
| FPAA1 | 150 kHz | FE FE 04 78 BB BA 58 03 | 144.6 kHz |
| FPAA2 | 277 kHz | F1 F1 07 D2 A9 A9 93 05 | 258.0 kHz |
| FPAA3 | 493 kHz | 89 89 07 D2 9A 99 EB 08 | 463.3 kHz |

Okika's MIT-licensed FPAASonar code (generated by their design tool) maps other CAMs'
capacitors to (bank, byte) addresses with 8-bit codes, and a CAM placed in another CAB
carries the same bytes at that CAB's bank, so CAB data relocates by bank offset.

## Verified configurations

Okika's own sample designs for this board, programmed with `pika program` and measured on
the IO5 lines (5 Dec 2026). Every one configured with ACTIVATE and ERR_B high.

| File (tests/data) | Bytes | IO5 outputs |
| --- | --- | --- |
| okika_4osc.ahf | 445 | sines at 80.2 / 149.0 / 272.6 / 489.6 kHz |
| okika_4osc_dig.ahf | 197 | 50 % digital at about 80 / 149 / 269 / 454 kHz (FPAA0 IO5N 245 kHz) |
| okika_4osc_comp.ahf | 577 | IO5P: comparator, about 33 % duty at the oscillator frequency; IO5N: about 15 kHz, 50 % |
| okika_4osc_sq.ahf | 453 | squares at about 80 / 147 / 282 / 459 kHz |
| okika_4osc_sawsq.ahf | 537 | IO5 static (P low, N high): its outputs are elsewhere |

The variants move CAMs and change routing and I/O cells (CAB1 bytes 13-31, bank 04,
banks 01-02), so they are reference fragments rather than parameter diffs.

## Sine oscillator

Sweeping each of the eight CAB bank A bytes of Okika's 80 kHz oscillator with live
updates (data in `crates/aarnn-an231/tests/data/sweeps`) gives a two-integrator
switched-capacitor loop:

```
f = f_cab / (2 pi) * sqrt( C3 * C6 / ((C0 + C1) * (C4 + C5)) )
```

| Bytes | Role |
| --- | --- |
| 0+1, 4+5 | the two integrator capacitors, each split over two 8-bit arrays |
| 3, 6 | the two coupling capacitors |
| 2, 7 | amplitude control, about C3/30 and C6/29.4; large values stop the oscillation |

`f_cab` is Clock0: ACLK / (2 x bank 00 byte 7), 4 MHz in Okika's designs. The model
predicts Okika's four oscillators within 1.6 %. `cam::SineOscillator::synthesize`
picks codes the way Okika's tool does (large, nearly equal integrators), and
`cam::choose_clock0_code` picks Clock0 so that 2 pi f / f_cab stays near 0.12. On
hardware, with closed-loop correction:

| Target | Measured |
| --- | --- |
| 500 Hz | 501 Hz (+0.30 %) |
| 5 kHz | 4999 Hz (-0.02 %) |
| 20 kHz | 20010 Hz (+0.05 %) |
| 123456 Hz | 123333 Hz (-0.10 %) |
| 300 kHz | 300845 Hz (+0.28 %) |
| 400 kHz | 400203 Hz (+0.05 %, CAB clock 4 MHz) |

Each retune is a 15-19 byte update frame with no reset.

With the system prescaler (bank 00 byte 9: ACLK / (2 x value), 0 = none; mapped from
40.0 kHz at 01 down to 156.6 Hz at FF) `cam::choose_clocks` picks both clock codes, and
`pika osc --allow-clock` reaches biological rhythms live and closed loop:

| Target | Measured | CAB clock |
| --- | --- | --- |
| 1 kHz | +0.18 % | 52.3 kHz |
| 100 Hz | +0.37 % | 5.24 kHz |
| 40 Hz (gamma) | +0.31 % | 2.09 kHz |
| 10 Hz (alpha) | -0.05 % | 524 Hz |
| 6 Hz (theta) | -0.47 % | 314 Hz |
| 1 Hz (delta) | +0.20 % | 62 Hz |

Below 2 kHz the measurement takes about 2000 evenly spaced samples per period
(`Gpio::sample_spaced`).

### Real-time rhythms (open loop)

Closed-loop tuning measures several periods per pass, which takes seconds at biological
rates. For live control `pika serve` has a fast path:

1. `{"op":"band","chip":0,"lo":1,"hi":100}`: `cam::band_clocks` picks one CAB clock for
   which every frequency in the band is inside the oscillator's range. One clock spans
   about 200:1. The band's centre is placed near 2 pi f / f_cab = 0.12. The new clock and
   a parked oscillator go out in one WRITE_DATA_CLK frame, then the clock settles for
   0.6 s. The clock is chip-wide, so one chip serves one band at a time.
2. `{"op":"rhythm","chip":0,"freq":8.5}`: `cam::SineOscillator::synthesize_fast` searches
   coupling codes near balance, stops at the first integrator row that holds a solution
   within 0.01 %, and remembers recent results. The codes go out as a capacitor-only
   update frame of about 16 bytes, and the status pins are checked 20 us later. No
   measurement is made. The aim is corrected by the measured/model ratio that the service
   learns from closed-loop tunes (`BoardState.osc_corrections`).

Measured on crowpi2 (FPAA0, band 1-100 Hz, CAB clock 800 Hz), open loop, held-out
targets:

| Target | Measured |
| --- | --- |
| 2.5 Hz | -0.30 % |
| 8 Hz | +0.41 % |
| 40 Hz | +0.01 % |
| 97 Hz | +0.58 % |

The bus write and status check take a median of 53-107 us. A local client on one persistent
connection sustained 885 updates/s: synthesis takes 0.4 us when memoised and 29 us on a
first visit. Before the early exit and the memo it took 1.3 ms, and the rate was 378/s.

A connection may carry many requests and is closed after 30 s, so a streaming client
cannot starve the others or the health check. Clients reconnect transparently
(`aarnn_an231::client::PikaClient`). Fast updates are not fsynced one by one. Before the
first one, the record on disk is marked `needs_heal`, and the real record is flushed once
updates pause for a second. If the process dies in between, the next start heals the chips
back to the saved contents instead of planning against a stale record.

### Capacitor calibration

The model assumes each capacitor code equals its value. Real arrays don't: binary-weighted
arrays have steps at their bit transitions. `{"op":"calibrate","chip":0}` (about 2.5 min;
`"pin":"n"` or `"cab":3` for another slot, `"step":2` for every other code, `"pause_ms"` to
rest the GPIO sampler between points so the SoC stays cool)
measures the effective capacitance of every code of the oscillator's six frequency-setting
bytes on one chip. Each byte is stepped through 1-255 on the design's fast clock while the
others hold. Since f is proportional to sqrt(C3 C6 / (S1 S2)), each code's capacitance
follows from the frequency, and the base frequency is re-measured around every byte to
cancel drift. The service stores the table in `caps.json` beside the record (it survives
`program`, since it describes the silicon, not the design). From then on, `band`,
`rhythm` and `osc` choose codes for that chip by their measured values
(`cam::CapTable`, `SineOscillator::synthesize_cal`).

On FPAA0 (CAB1), codes from 128 up are within about 0.5 % of nominal, except at the
binary-weighted steps: the coupling arrays' upper half is 2.2 % low. Small integrator codes
carry about +7 units of parasitic capacitance. With the table, open-loop held-out rhythms
over the EEG bands (1-80 Hz, 20 targets) improved from a mean |error| of 0.50 % (max
2.30 %) to 0.33-0.38 % (max 0.79-0.99 %) over two runs; see docs/ames/gap-assessment.md.

### An open hardware issue: stalled update frames

On a prescaled clock (for example the 30-80 Hz band's 2564 Hz CAB clock), some complete
oscillator code sets leave the chips mid-frame: ACTIVATE and CFGFLG_B go low while ERR_B
stays high. The failure repeats for that code set and that starting state; it is not
random. Other code sets, and single-byte writes of the same values, are accepted. Padding
the frame with null bytes did not help, and the status pins do not drop after a clock
change on its own, so the root cause is unknown. The service recovers automatically:

1. The rejected update marks the record `needs_heal`.
2. The service heals at once (about 130 ms).
3. It records the code set as avoided for that chip, CAB and clock (`BoardState.avoided`;
   re-programming the same design keeps the list).
4. It retries once. Synthesis then avoids the coupling codes (bytes 3 and 6) of every
   rejected set at that clock: the three sets rejected at the 2564 Hz clock all had
   C3 = 87, with different integrators.

`status` reports the count as `auto_heals`. In 12 repetitions of the failing sequence, the
two rejections were recovered and no request failed. Safeguards:
- Heals keep their 30 s backoff whoever triggers them, because each heal resets all four
  chips.
- A heal whose replay of a chip's live changes is itself rejected resets that chip's record
  to its primary configuration (`reverted_chips` in the heal report), so the record stays
  true.
- Every live write first checks that the chips are ready. Fast updates read the status pins
  after several periods of the prescaled system clock, not a fixed 20 us.

Operations that write many times (osc, duty, band, calibrate) save a copy of the record
marked `needs_heal` before they start, so a crash part way heals instead of trusting a
stale file. `measure` and `osc` refuse targets below 0.5 Hz: one measurement takes about
six periods, during which the service answers no one.

### Measurement precision

A ~6-period measurement at 5-12 Hz repeats to 0.14-0.21 % s.d. (0.4 % range), so a
closed-loop target tighter than about 0.3 % at biological rates cannot be verified with
one measurement.

Bank 00 byte 8 is a clock power-up mask: the oscillator runs only while bits 0 and 2 are
both set (05, 07, 15, 25, 45, 85 work; 00, 01, 04, 06, 0A stop it), and the upper bits do
not affect it. Okika's designs fit bit 0 = master enable and bits 2-5 = Clock0-Clock3
power-ups (4osc 05: Clock0; 4osc_sq 0D: Clock0+1; 4osc_dig 25: Clock0+3; FPAASonar 1D:
Clock0+1+2). Only bits 0 and 2 are confirmed on hardware.

## Comparator (pulse width)

In Okika's `4osc_comp` the comparator sits in CAB1 and slices the sine oscillator, which
the design moved to CAB4 with every byte identical (a CAM relocates by +2 banks per CAB).
Sweeping CAB1 bank A bytes 0 and 1 live (`tests/data/sweeps/comp_*`) gives a threshold
of C1/C0 times a reference, against an oscillator peak of about 1.472 of it:

```
duty = acos( (C1 / C0) / 1.472 ) / pi     (0 once C1/C0 >= 1.472)
```

The frequency does not move. `cam::Comparator` predicts and synthesises the codes;
`pika duty --chip 0 --duty 0.25` (or `{"op":"duty",...}` on `pika serve`) sets it closed
loop. On hardware: 0.10 -> 0.102, 0.25 -> 0.248, 0.45 -> 0.449, each a 10-byte update.

### The comparator as an ADC

With the threshold fixed at C1/C0, the measured duty gives the peak of a sine input:
`peak = (C1/C0) / cos(pi * duty)` (`Comparator::sine_peak_from_duty`). On crowpi2 it read
Okika's oscillator at 1.505 x the comparator reference, and showed the oscillator's
amplitude bytes (CAB bank A bytes 2 and 7): byte 2 damps (peak 1.785 / 1.505 / 0.927 at
codes 1 / 2 / 3; the oscillation stops at 4), byte 7 regenerates (1.514 at 2 rising to
1.902 at 12; stops at 1). This gives AMES an on-chip analogue measurement path where the
Pi only sees digital lines.

## Sources

- Okika Pi.Ka Board Python Programming Quick Start (Rev 4 PCB, with schematic) and the
  `pikapy` sample code and `.ahf` files: https://github.com/okikajre/pikapy (MIT-0). The
  samples under `crates/aarnn-an231/tests/data` come from that repository.
- Anadigm AN231E04 user manual UM000231-U001 (archived anadigm.com), Okika AN231E04UM-G,
  timing notes ANU002/ANU003A/ANU004 and AN310.
- Okika FPAASonar (generated C API with capacitor addresses):
  https://github.com/OkikaTechnologies/FPAASonar (MIT).
- AnadigmDesigner2 is free from okikadevices.com (Windows); its design files (`.ad2`,
  `.okt`) are encrypted, so mapping is done from its exported configuration data only.
