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
| Host record of chip contents (no readback on the board) | Done (`BoardState`, persisted JSON). |
| Frequency measurement on the IO5 lines | Working (about 14 MS/s GPIO sampling). Absolute accuracy drifts by a few percent between runs; calibration against a known clock is pending. |
| CAM parameters to capacitor codes | Partly known (see "Parameters"); the sine oscillator mapping is the first target. |
| Routing and IO-cell bits (banks 00-02) | Unknown. To be mapped by comparing tool exports, never by streaming guesses. |

## Using the tool

On the Pi (build with `cargo build --release --features pika` inside the crate):

```bash
pika program design.ahf                    # reset + primary configuration of all chips, writes the state file
pika measure                               # frequency on each FPAA's IO5P/IO5N
pika plan --chip 0 other.ahf --target-chip 1   # print the update frame, no hardware access
pika update --chip 0 other.ahf --target-chip 1 # send it, check ERR_B/ACTIVATE, record it
pika status
```

Off the Pi (no feature needed): `pika parse`, `pika dump`, `pika diff`.

The state file (default `~/.local/state/aarnn-an231/board.json`) is the only record of
what the chips hold, because the Pi.Ka does not connect MISO: nothing can be read back.
`pika program` creates it; `pika update` changes it only after the board accepts an update.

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
