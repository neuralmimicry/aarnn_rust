# Pi.Ka stacking and the CrowPi2 lab board

This page answers the owner's note of 5 Dec 2026:

> the current pi.ka fpaa in use is an rpi-hat version. additional pi.ka units can be stacked
> (I think upto 8) onto a single rpi. additional wiring to the crowpi2's specialised lab
> circuitboard (see elcrow crowpi2 website for details/tech specs) 'may' give additional usable
> functionality, if wired/connected, beyond just the fpaa device

It was researched on 5 Dec 2026 from public vendor documents and from this repository. No hardware
was changed. On crowpi2 the only actions were read-only: `pinctrl get`, `gpioinfo`, `config.txt`,
`ps`, and reading the vendor scripts and lesson code under `/usr/share/.user`. No pin was written
and no service was stopped. The owner does all physical wiring, so every proposal ends with a step
list.

**Confidence** for each fact:

- **High:** a vendor document states it, or it was measured on our board.
- **Medium:** read from a vendor schematic image, or two consistent secondary sources agree.
- **Low:** an inference, or the sources disagree.

Source numbers such as [S1] refer to the list at the end.

**Status** of each proposal:

- **SAFE TO TRY.**
- **NEEDS VERIFICATION:** check the named point before wiring.
- **DO NOT.**

## Summary

- **How many boards.** Okika gives no maximum.
  - The Quick Start says "the limit for vertical Pi.Ka board stacking has not been determined and
    will depend on whether the power is supplied from the barrel jack or the Raspberry Pi"
    [S1 p.25]. The product page gives no number either [S3]. *High.*
  - "Up to 8" is the limit of other stackable HATs that set each board's identity with on-board
    jumpers, for example MCC's DAQ HATs [S20]. The Pi.Ka has no address jumpers.
  - The configuration protocol allows 255 chips per chain [S5], which is about 63 boards. The
    practical limits are much lower: power, the shared IO5 lines, and loading of the shared
    open-drain lines.
  - Recommendation: add one board first (2 boards), then go to 4. For more FPAAs than that, add
    another Pi with its own Pi.Ka behind the fpaa-gateway (branch feat/fpaa-distributed). One host
    resetting or erroring then never takes the other boards down with it.
- **How boards are addressed.** Not by chip select, jumper or GPIO enable.
  - All boards form one daisy chain. Board k's FPAA3 `LCC_B` selects board k+1's FPAA0 `CS1_B`
    through a 20-way ribbon from J13 to J11.
  - All 4N chips share `CS2_B` (the Pi's CE0), `SCLK` and `SI`; each board re-buffers these three.
    They also share `RESET_B`, `CFGFLG_B`, `ACTIVATE` and `ERR_B`.
  - Each chip takes its logical address (`ADDR1` = 1 to 4N) from its own frame in one primary
    configuration stream. *High* [S1, S5].
- **What to buy and set for 2 boards (§1.7):**
  - one more OTC2310K04-PIKA (US$156 [S3]);
  - a Samtec FFSD-10-D ribbon (2x10, 1.27 mm) [S12];
  - a 7-12 V barrel-jack supply for the new board.
  - On the new (upper) board, remove R9 and the seven 0 Ω links R95, R52, R55, R57, R69, R71 and
    R72 [S1 p.25].
  - Only one board may drive each IO5 position.
  - Leave every HAT EEPROM blank.
- **CrowPi2 lab board.** It cannot share the Pi's GPIO path with the Pi.Ka.
  - With its switch at A, 16 module lines land on Pi.Ka pins, including `RESET_B`, `ACTIVATE`,
    `CFGFLG_B` and `ERR_B` (§2.3).
  - These can be used without a conflict, each by wiring that one signal on its own:
    - the I2C modules: LCD1602 at 0x21, 7-segment display at 0x70, BH1750 light sensor at 0x5C;
    - the tilt sensor (GPIO22) and the vibration motor (GPIO27);
    - the MCP3008 ADC on SPI0 CE1 (GPIO7), only if `pika serve` arbitrates the bus.
- **Real waveforms.**
  - The CrowPi2's ADC is a 10-bit MCP3008 [S16, S18]. Its datasheet limit is 200 ksps at 5 V and
    75 ksps at 2.7 V; from Linux, about 10-20 ksps in practice. That is enough for the 1-100 Hz
    rhythms, but not for Okika's 80-490 kHz oscillators.
  - The cheapest real fix is a Raspberry Pi Pico on USB (RP2040: 12-bit, 500 ksps [S19]). It reads
    the same IO5 lines that the Pi reads.
  - For the full band, use a USB instrument such as the ADALM2000 (2 differential channels, 12-bit,
    100 MSPS [S22]).
- **Software for N boards (§4).** The control pins and the host lock stay the same, because one
  chain is one bus with one reset. The changes:
  - compose a 4N-chip primary stream with unique `ADDR1` values and internal pull-ups on one chip;
  - map each chip to its board and position, with IO5 probes only where they exist;
  - make ACLK configurable, since it is hard-coded to 16 MHz;
  - send every other SPI0 user through `pika serve`.

## 1. Stacking Pi.Ka boards

### 1.1 What Okika documents

| # | Finding | Conf. | Source |
| --- | --- | --- | --- |
| 1 | The board "is designed to support chaining of multiple boards if more than 4 FPAAs are required". Boards connect by ribbon from J13 (NEXT) of one board to J11 (PREV) of the next: "A 0.635mm pitch ribbon cable with 2x10 1.27mm pitch connector". | High | S1 p.25 |
| 2 | Vertical stacking with other HATs and other Pi.Ka boards is supported. It "is not necessary because power can be applied to each Pi.Ka board through the barrel jack". | High | S1 p.25 |
| 3 | The vertical stacking limit "has not been determined and will depend on whether the power is supplied from the barrel jack or the Raspberry Pi". | High | S1 p.25 |
| 4 | Unmodified boards on one Pi: Q1 pulls every board's FPAA0 `CS1_B` low, so "each board's FPAA0 will respond as if it were the first chip in the chain". The IO5P/IO5N of each FPAAn "will be connected in parallel to the matching FPAA on the vertically stacked boards". | High | S1 p.25 |
| 5 | For vertical stacking, on every board except the first: remove R9 (so `CS1_B` comes from the previous board), and remove R95, R52, R55, R69, R72, R57 and R71 (so the configuration signals come "by buffered versions from the previous board"). | High | S1 p.25, Fig. 7 |
| 6 | "Vertically stacked boards should only configure IO5 as an output on one FPAA in the stack to avoid conflicting outputs, which can damage the FPAAs." | High | S1 p.25 |
| 7 | `ACLK_SEL[1:0]` = 01 selects the "J11 reference clock from previous stacked Pi.Ka" (also in `spitest.py`). | High | S1 p.4, S2 |
| 8 | Product OTC2310K04-PIKA, US$156: "Daisy-Chaining & Stackable Design", "automatic selection between Raspberry Pi power and an external 7–12V supply". No maximum number of boards is given. | High | S3 |
| 9 | "The board also supports daisy-chaining and vertical stacking via jumper resistors". The barrel jack is 2.1 mm ID / 5.5 mm OD, 7-12 V, "with automatic switching to the external source when connected". | High | S4 |
| 10 | Chains hold up to 255 FPAAs with 8-bit addresses 0x00-0xFE; 0xFF broadcasts an update to every chip. | High | S5 §3.1 |
| 11 | A chain has a common `CS2b`, `SCLK` and `SI`; each chip's `LCCb` drives the next chip's `CS1b`; `CFGFLGb`, `ACTIVATE` and `ERRb` are commoned. | High | S5 §3.1 |
| 12 | "Only one device in a multi-FPAA system should have its internal PULLUPS set." | High | S5 §3.1 |
| 13 | A primary-configuration error resets every chip in the chain. For an update error the `ERRb` pulse is "pre-programmable to be short or long": short gives a local reset, long resets the whole chain. | High | S5 §3.1 |
| 14 | "For large numbers of FPAAs it may be necessary to buffer clock lines, and possibly data lines too." | High | S5 §4.1 |

### 1.2 What the Rev 4 schematic shows

These facts are read from the schematic images in the Quick Start (pp. 13-24), so they are
**Medium** unless marked otherwise.

- **J11 and J13 connectors.** Both are Samtec FTSH-110-01-F-DV-K-P (2x10, 1.27 mm).
  - They carry: 3.3 V (pin 1), grounds, `SCLK`, `SI`, `CS2_B`, `CS1_B`/`LCC_B`, `RESET_B`,
    `CFGFLG_B`, `ACTIVATE`, `ERR_B` and `ACLK_REF`.
  - They also carry an analogue link: FPAA3's I3/O3 on one board connects to FPAA0's O3/I3 on the
    next. The schematic says these are "wired ... so that they would daisy-chain in an
    'input-to-output' configuration". [S1 p.22]
- **Buffering towards the NEXT board.**
  - `SCLK`, `SI`, `CS2_B` and FPAA3 `LCC_B` leave through a 74AHCT86 (XOR gates used as buffers).
    It is powered from the next board's 3.3 V through J13 pin 1.
  - The open-drain lines and `RESET_B` leave through two TCA39306 bidirectional translators
    ("Voltage translators configured in switch mode per datasheet"). Their enable also comes from
    the next board's 3.3 V.
  - "Buffers are only powered if we have a chained HAT connected to the NEXT connector."
  - Footprints for 10 kΩ pull-ups sit on both sides of the translators; the schematic calls them
    "External placeholders put in place, JIC", so they may not be fitted. [S1 p.22-23]
- **Source selection by 0 Ω links.** Each configuration net is taken either from the Pi header or
  from J11.
  - From the Pi header: R95 `SCLK`, R52 `MOSI`, R55 CE0, R57 `RESET_B`, R69 `CFGFLG_B`,
    R71 `ACTIVATE`, R72 `ERR_B`.
  - From J11: R48, R49, R51 and R73-R76.
  - The schematic note: "If connected to RPi host, signals originate from host and PREV connector
    signals float. If not connected to RPi host, all signals should be from PREV connector and host
    signals float." [S1 p.19]
- **First board in the chain.** Q1 grounds FPAA0 `CS1_B` whenever the Pi's 3.3 V is present ("If
  HAT is attached to the host, we need to ground CS1_B as its the first in a possible chain of
  HATs"). R9 (4.7 kΩ) feeds Q1's gate from the Pi's 3.3 V. [S1 p.22]
- **No clock on J13 by default.** `NEXT_ACLK_REF` is fed from FPAA2's ACLK through a 0 Ω resistor
  that the schematic marks as not fitted (the designator is partly hidden; probably R84).
  - Selecting 01 on the next board would therefore pick an undriven input. *Medium-low.* [S1 p.19]
- **Clock path on each board.** [S1 p.21]
  - An Abracon ASDDV 16.000 MHz MEMS oscillator. Its enable is `LCL_ACLK_REF_EN`, with a 10 kΩ
    pull-down (R127) and the note "Enabled by RPi host".
  - Then a TMUX1104 4:1 mux. A0/A1 are `SEL0`/`SEL1`, with 100 kΩ pull-downs (R177, R178); the
    pull-up footprints are not fitted. Default: "Local 16MHz XO".
  - Then an NB3N2304 1:4 low-skew buffer, which drives each chip's ACLK through 100 Ω.
- **HAT ID EEPROM.** A 4k x 8 part. A2-A0 and WP are tied to ground (address 0x50, writes
  enabled), with 4.7 kΩ pull-ups (R77, R78) to the Pi's 3.3 V. [S1 p.19]
- **Power.** [S1 p.19-21]
  - Barrel jack (7-12 V) → MP1477 buck converter → `5V0_SYS`.
  - The Pi's 5 V → diode D6 → P-MOSFET Q9 → `5V0_SYS`. "Barrel jack has priority power delivery
    over host."
  - Two LD39050 LDOs, each marked "500mA", make `3V3_FPAA` (digital) and `3V3A_FPAA` (analogue).
  - The Pi's 3.3 V feeds only the EEPROM and the reset and Q1 gate logic.
  - Note at the Pi connector: "Max pull allowed from 5V rail is 1500mA or about 7.5W. Recommended
    to use the 5V rail only for power and not use the 3.3V rail from the host."
  - D6 also stops a board powered from its jack from feeding the Pi's 5 V.
- **Reset.** [S1 p.19]
  - `HOST_RESET_B` (GPIO26) drives Q3, with a 100 kΩ pull-down (R87). Q3 drives Q2, and Q2 pulls
    `FPAA_RESET_B` low; R82 (10 kΩ) pulls it up to `3V3_FPAA`.
  - So a floating GPIO26 holds the chips in reset. This matches crowpi2 (docs/an231/README.md).
    *High.*
- **The Pi connector J9** is a Samtec ESQ-120-24-L-D elevated socket: a stack-through header.
  [S1 p.19]
- **IO5 wiring.** Each chip's IO5P/IO5N runs straight to the Pi connector, with no series part.
  [S1 pp.15-18]
- **MISO.** The Pi's MISO pin (header pin 21) is routed to the board but not connected (marked
  "X"); each chip's `SO` pin is also not connected. Nothing can be read back. *High* (matches
  README).

### 1.3 Which signals are shared and which are per board

The table describes a vertical stack built as in §1.1 item 5: each upper board has the resistors
removed and a J13→J11 ribbon to the board below it.

| Signal | Pi BCM (header pin) | In a vertical stack | Conf. |
| --- | --- | --- | --- |
| `SCLK`, `SI` (MOSI), `CS2_B` (CE0) | 11 (23), 10 (19), 8 (24) | Board 1 takes them from the Pi. Boards 2..N take buffered copies from the board below over J11. One SPI target holds 4N chips. | High |
| `CS1_B` | none | Per board. Board 1: Q1 to ground. Board k: the previous board's FPAA3 `LCC_B`, over J13→J11. | High |
| `RESET_B` | 26 (37) | Board 1's Q2/Q3 drive it. Boards 2..N receive it over J11 through TCA39306. All 4N chips reset together. Every board's Q3 gate still sits on GPIO26 through the header, each with 100 kΩ to ground (8 boards: about 12.5 kΩ, easily driven). | Medium |
| `CFGFLG_B`, `ACTIVATE`, `ERR_B` | 23 (16), 24 (18), 25 (22) | One wired-AND net across all boards. Board 1 connects it to the Pi; the others join it over J11. | Medium |
| `ACLK_SEL0`/`ACLK_SEL1`, `LCL_ACLK_EN`, `ACLK_REF` | 5 (29), 6 (31), 14 (8), 4 (7) | Header pins, so every board sees the same values. All boards use their own oscillator (00), all use TP1 (10), or all use GPCLK0 (11). 01 cannot be chosen per board unless these pins are cut between boards. | Medium |
| IO5P/IO5N of FPAAn | 16/17, 18/19, 20/21, 12/13 | Paralleled across boards. Only one driver is allowed per line. | High |
| `ID_SD`/`ID_SC` | 0 (27), 1 (28) | Paralleled: N EEPROMs at 0x50 and N pairs of 4.7 kΩ pull-ups. | Medium |
| 3.3 V, 5 V | pins 1/17, 2/4 | From the Pi; each board uses the Pi's 5 V only when it has no barrel supply. | Medium |
| Per board | none | 16 MHz oscillator, clock mux and buffer, regulators, barrel jack, Rauch filters J1-J8, switches, analogue headers J10/J12. | High |

**A ribbon-only chain** has boards beside the Pi, not on its header, each with its own barrel
supply.

- Per the schematic note in §1.2, such boards take every configuration signal from J11, and their
  host-side nets float. Their IO5 lines reach nothing.
- **Clock problem.** On such a board `LCL_ACLK_REF_EN` floats and R127 pulls it low, and `SEL`
  floats to 00. Its oscillator is therefore off and its chips get no ACLK.
- `ERR_B` stays low until ACLK runs, and `ERR_B` is shared, so one clockless board holds the whole
  chain in error.
- Possible fixes:
  - tie that board's `LCL_ACLK_REF_EN` (J9 pin 8) to its own `3V3_FPAA` (J10 pin 36); or
  - fit the `NEXT_ACLK_REF` resistor on the upstream board and a `SEL0` pull-up on this board, so
    that SEL = 01.
- This is inferred from the schematic and not documented by Okika: *Low-medium*. Ask Okika (§1.8)
  before relying on it.

### 1.4 HAT ID EEPROM with several boards

- Okika ships the EEPROM blank: it "is provided for customer use but is not programmed by Okika"
  [S1 p.3]. On crowpi2 the firmware reports no HAT: `/proc/device-tree/hat` is absent (S17).
  *High.*
- The Pi.Ka uses GPIOs 2-27, so under the HAT+ specification it is a "Standard" board, with its
  EEPROM at 0x50. Only one Standard HAT may be on a Pi at a time. The specification also says
  that only the EEPROM and its pull-ups may connect to `ID_SD`/`ID_SC` [S6 p.5, §3.1-3.2].
  *High.*
- Advice:
  - Leave every board's EEPROM blank. Blank chips answering together read the same 0xFF bytes, so
    the firmware simply finds no valid HAT.
  - To use the EEPROM later (for example to auto-load an overlay), program board 1 only, and
    remove U5 or its pull-ups R77/R78 on the other boards, because the address is fixed in
    copper.
  - With 8 boards the paralleled pull-ups come to about 590 Ω (5.6 mA when the line is low). The
    specification calls for 3.9 kΩ. Removing R77/R78 on boards 2..N fixes this.
  - **NEEDS VERIFICATION** only if the EEPROM is ever used.
- **Observation on crowpi2.** GPIO0 (`ID_SD`) is configured as an output driving low (S17,
  5 Dec 11:40 UTC), so about 0.7 mA flows through R78.
  - This is harmless, but the EEPROM cannot be read while it stays that way.
  - It is not set by `pika`, nor by the vendor scripts checked in §2.4; the cause is unknown.

### 1.5 Power budget

- **Per chip** at 3.3 V [S7 §1.5.12]: 15 mA (small circuit), 42 mA (nominal circuit), 67 mA
  typical and 75 mA maximum (high power). Maximum dissipation is 0.25 W per chip [S7 §1.1].
  *High.*
- **Per board (estimate):** four chips draw 60-300 mA at 3.3 V. The oscillator, the clock buffer,
  the buffers and two power LEDs (270 Ω each, about 5 mA) add to that.
  - The LDOs pass their output current through from 5 V, so a board needs roughly 0.1-0.35 A at
    5 V (0.5-1.7 W).
  - *Low-medium:* this is an estimate, not a measurement. Measure it with an inline USB or bench
    meter on the barrel input when the second board arrives.
- **Rails:** each board has two 500 mA LDOs (§1.2), which is ample.
- **From the Pi:**
  - The Pi.Ka schematic allows 1.5 A from the Pi's 5 V.
  - A Pi 4 needs a 3.0 A supply, uses about 600 mA itself, and allows up to 1.2 A for USB
    peripherals [S8].
  - On crowpi2 the Pi's 5 V comes from the CrowPi2 supply, which also runs the screen and the lab
    board [S10, S11]. That supply is USB-C 5 V/5 A on current units, and 12 V DC or micro-USB
    5 V on V1.4 units.
- **Advice:**
  - Keep one board on the Pi's 5 V, as today.
  - Give every added board its own 7-12 V supply with a 2.1/5.5 mm plug [S4]; about 0.5 A
    capacity is plenty by the estimate above. The jack takes priority, and D6 prevents
    back-feeding the Pi.
  - Check the plug polarity against the jack before connecting; the documents do not state it.
- **Oscillators:** each board has its own 16 MHz oscillator (Abracon ASDDV, §1.2). They run
  independently and are not phase-locked. The clock options are in §3 (d).

### 1.6 What crosses between boards that matters for AARNN

- **An analogue path between boards with no wiring.** Board k's FPAA3 IO3 connects to board k+1's
  FPAA0 IO3 through the ribbon [S1 p.22]. A design can pass a signal from one board to the next,
  for example to couple an oscillator on one board into a layer on the next.
  - FPAA0 IO3 is also on the backbone switches (SW1), so the usual rule applies: never two outputs
    on one net [S1 p.11].
- **Everything resets together.** One shared `RESET_B` and one shared `ERR_B` mean that a heal, or
  an error during a primary configuration, resets every chip on every board [S5 §3.1].

### 1.7 Two-board vertical stack: what to buy, board changes and steps

**Buy:**

1. One more OTC2310K04-PIKA, US$156 [S3].
2. One Samtec FFSD-10-D-xx.xx-01-N ribbon: 2x10, 1.27 mm, IDC at both ends, mates with FTSH
   [S12]. Choose `xx.xx` (inches) to suit the distance from J13 on the lower board to J11 on the
   upper board once the stack is assembled.
3. A 7-12 V DC supply with a 2.1/5.5 mm plug, rated 0.5 A or more, for the upper board.
4. M2.5 standoffs at HAT spacing. Add a 2x20 stacking extender if the ribbon connectors or the
   J10/J12 headers foul the upper board.

**Rework on the upper board only** (Okika's instruction [S1 p.25]):

- Remove R9.
- Remove R95, R52, R55, R57, R69, R71 and R72.
- The lower board, which is the one on crowpi2 today, is unchanged.

**Steps:**

1. On crowpi2, stop the service (`sudo systemctl stop pika-serve`), shut the Pi down and remove
   power.
2. Do the rework on the new board. With a meter, check:
   - R9 and the seven links are open;
   - J11's `SCLK`/`SI`/`CS2_B`/`RESET_B`/status pins have continuity to the matching chip pins,
     which shows that R48, R49, R51 and R73-R76 are fitted. The guide does not say they are, so
     check (**NEEDS VERIFICATION**).
3. Set every switch (SW1-SW7) on the new board to OFF, so that no analogue paths are joined yet.
4. Mount the new board above the existing one. Fit the ribbon from J13 on the lower board to J11
   on the upper board. Connect the barrel supply to the upper board.
5. Before any software runs, power up and check:
   - both boards' power LEDs (D1, D3) are lit;
   - the Pi still boots;
   - with RESET_B released, `ERR_B` goes high once ACLK runs on both boards.
6. With the ribbon fitted, every chip in the chain must be configured. An unconfigured chip holds
   the shared `ACTIVATE` low [S5 §3.1], so a 4-chip stream would leave board 1's circuits
   inactive too.
   - Program only with a composed 8-chip primary stream (§4).
   - In that stream the upper board's chips must not drive IO5. Okika's samples all drive IO5,
     so the variant must come from Okika's design tool.
7. Until that design exists, do not fit the upper board. On the header it would be powered from
   the Pi's 5 V, and its unconfigured IO5 pins would sit on the same lines as board 1's.

### 1.8 Questions to send Okika (contact@okikadevices.com [S5])

1. Are R48, R49, R51 and R73-R76 (configuration nets from J11) fitted by default on Rev 4?
2. What is the designator of the `FPAA2_ACLK` → `NEXT_ACLK_REF` resistor, and is it fitted? What
   clocking do they recommend for 2-8 boards?
3. The 74AHCT86 on the NEXT link runs from 3.3 V. TI specifies its SN74AHCT86 at 4.5-5.5 V
   [S23]. Which vendor's part is used, and is it rated at 3.3 V? (Nexperia's page could not be
   read.)
4. What is the largest number of boards they have run, at what SPI clock, and with which pull-up
   arrangement? Their samples set PULLUPS on all four chips, while AN310 says one chip per
   system.
5. How should a ribbon-only downstream board, one that is not on a Pi header, be clocked?

## 2. The CrowPi2 lab board

### 2.1 How the lab board reaches the Pi

- **The connection switch.** The "Raspberry Pi and PCBA connection switch" has two positions
  [S13]:
  - left (A): "connect the Raspberry Pi GPIO port to the sensors and modules";
  - right (B): the Pi's GPIOs go to the 40-pin GPIO header, and the on-board modules can no longer
    be controlled.
  - The V1.4 manual's FAQ: "make sure that GPIO toggle switch have been switched to A" [S10].
    *High.*
- **Mounting.**
  - Current units mount the Pi upright in a rear compartment, joined through an "interface board"
    and a 6-pin cable [S11].
  - V1.4 units use a micro-HDMI adapter board and a separate power lead [S10]. *High.*
  - Which revision crowpi2 is has not been checked (DHT11 on V1.4, DHT20 on V2.0).
- **Current state on crowpi2 (inferred).** The lab board is not on the Pi's GPIO path today.
  - The I2C bus showed none of the lab board's devices during the 4 Dec bring-up.
  - The owner's note says the board is not wired. *Low-medium:* the owner should confirm.

### 2.2 Modules and interfaces

The pin assignments come from Elecrow's spreadsheet [S15], posted on their forum [S14], and were
cross-checked with the vendor lesson code installed on crowpi2 [S16]. The module list comes from
the manuals [S10, S11] and the forum [S13].

| Module | Interface | Pi resource (BCM) | Conf. |
| --- | --- | --- | --- |
| Relay | digital output | 21 | High |
| PIR motion sensor | digital input | 23 | High |
| Sound sensor (comparator: "always HIGH unless sound detected") | digital input | 24 | High |
| IR receiver | digital input, pull-up | 20 | High |
| 9G servo connector | PWM output, 50 Hz | 19 | High |
| Stepper motor connector | 4 digital outputs | 5, 6, 13, 25 | High |
| Buzzer | digital output | 18 | High |
| Vibration motor | digital output | 27 | High |
| Touch sensor | digital input, pull-up | 17 | High |
| 8x8 RGB matrix (WS2812-type, `rpi_ws281x`) | PWM/DMA data | 12 | High |
| Ultrasonic sensor | TRIG output, ECHO input | TRIG 16; ECHO 26 (spreadsheet and one vendor project) or 7 (the lesson) | Medium (sources disagree) |
| Tilt sensor | digital input | 22 | High |
| DHT11 (V1.4) / DHT20 (V2.0) | DHT11: single-wire data; DHT20: not checked | DHT11: 4 | High for DHT11; DHT20 Low |
| MCP3008 10-bit ADC: joystick y = ch0, x = ch1; 4x4 button matrix (resistor ladder) = ch4; heart-rate sensor lesson ch7 | SPI0 CE1 (`spidev0.1`), read at 1 MHz | 7 (CS), 9, 10, 11 | High |
| RC522 RFID | SPI0 CE0 (`spidev0.0`) | 8 (CS), 9, 10, 11 | High |
| 4-digit 7-segment display (HT16K33-type) | I2C 0x70 | 2, 3 | High |
| LCD1602 through an MCP23008 | I2C 0x21 | 2, 3 | High |
| Light sensor (BH1750-type) | I2C 0x5C | 2, 3 | High |
| I2C expansion port; I/O/ADC/UART expansion port ("five Raspberry Pi GPIOs, analog ports, I2C, serial ports, 3.3V and 5V") | headers | not tabulated | Medium [S13] |
| GPIO export (all Pi GPIOs), GPIO indicator LEDs, breadboard, cooling fan | headers and passives | not tabulated | Medium [S13] |

### 2.3 GPIO conflict table

- "Pi.Ka" is the board's own use of the pin [S1 p.2-4; `crates/aarnn-an231/src/pika.rs`].
- "Live" is the crowpi2 state from `pinctrl get` on 5 Dec 2026 at 11:40 UTC, with `pika serve`
  running [S17]. The IO5 levels are one snapshot of oscillating lines.
- "Verdict" applies if the lab board's GPIO path were connected with its switch at A:
  - CONFLICT: the two would fight, or the lab board would corrupt the FPAAs;
  - SHARED BUS: works only if the software arbitrates;
  - FREE: no Pi.Ka use.

| BCM (pin) | Pi.Ka use | Live | CrowPi2 module | Verdict |
| --- | --- | --- | --- | --- |
| 0 (27) | HAT EEPROM SDA, 4.7 kΩ pull-up | output, low (unexplained, §1.4) | none | none (HAT+ rule: nothing else on this pin) |
| 1 (28) | HAT EEPROM SCL | input, pull-up, high | none | none |
| 2 (3) | test point only (`TP_SDA`) | SDA1 | I2C: LCD 0x21, 7-seg 0x70, light 0x5C | FREE |
| 3 (5) | test point only (`TP_SCL`) | SCL1 | I2C, as above | FREE |
| 4 (7) | `ACLK_REF` (GPCLK0 into the clock mux, used only with SEL = 11) | input, pull-up, high | DHT11 data | CONFLICT if SEL = 11; otherwise tolerable (the mux input is off). The vendor `clear.py` drives it low. |
| 5 (29) | `ACLK_SEL0`, Pi output | output, low | stepper A | CONFLICT: the stepper lesson would change the ACLK source and stop the chips. |
| 6 (31) | `ACLK_SEL1`, Pi output | output, low | stepper B | CONFLICT, as above |
| 7 (26) | not connected on the Pi.Ka | output, high (`spi0 CS1`) | MCP3008 CS; ultrasonic ECHO in one lesson | FREE pin. The ADC is usable only with SPI0 arbitration (§3 A3). |
| 8 (24) | CE0 → `CS2_B` of every FPAA | output, high (`spi0 CS0`, driven by `pika`) | RC522 CS | CONFLICT: RFID traffic would be clocked into the FPAAs as configuration data. |
| 9 (21) | routed but not connected on the board | MISO | RC522 / MCP3008 data out | FREE |
| 10 (19) | `SI` | MOSI | RC522 / MCP3008 data in | SHARED BUS (the FPAAs ignore it while CE0 is high) |
| 11 (23) | `SCLK` | SCLK | RC522 / MCP3008 clock | SHARED BUS |
| 12 (32) | FPAA3 IO5P (FPAA output) | input, high | RGB matrix data | CONFLICT: Pi output against FPAA output (the vendor `clear.py` and the RGB lessons drive it). |
| 13 (33) | FPAA3 IO5N | input, high | stepper C | CONFLICT |
| 14 (8) | `LCL_ACLK_EN`, Pi output | output, high | UART TXD on the expansion port | CONFLICT if the UART is used (`enable_uart=1` is set; GPIO15 is RXD1). |
| 15 (10) | test point only | RXD1 | UART RXD on the expansion port | FREE |
| 16 (36) | FPAA0 IO5P | input, high | ultrasonic TRIG (Pi output) | CONFLICT |
| 17 (11) | FPAA0 IO5N | input, low | touch sensor output | CONFLICT: two outputs on one line |
| 18 (12) | FPAA1 IO5P | input, low | buzzer (Pi output) | CONFLICT (the buzzer and light lessons, and `clear.py`) |
| 19 (35) | FPAA1 IO5N | input, high | servo PWM; soil-moisture input in one lesson | CONFLICT |
| 20 (38) | FPAA2 IO5P | input, high | IR receiver output | CONFLICT: two outputs |
| 21 (40) | FPAA2 IO5N | input, high | relay (Pi output) | CONFLICT (relay lessons, `clear.py`) |
| 22 (15) | test point only | input, pull-down, low | tilt sensor | FREE |
| 23 (16) | `CFGFLG_B` (shared open drain) | input, high | PIR output | CONFLICT: the PIR would drive the flag that selects which chip takes an update. |
| 24 (18) | `ACTIVATE` (shared open drain) | input, high | sound sensor output (low on sound) | CONFLICT: a sound would pull `ACTIVATE` low and deactivate every circuit. |
| 25 (22) | `ERR_B` (shared open drain) | input, high | stepper D | CONFLICT: the driver input can hold `ERR_B` low, and the stepper lesson drives it, which resets the chips. |
| 26 (37) | `RESET_B` (gate of Q3), Pi output | output, high | ultrasonic ECHO (per the spreadsheet) | CONFLICT: every ping would fight the reset drive and reset the chips. |
| 27 (13) | test point only | input, pull-down, low | vibration motor | FREE |

**Count.** 16 lab-board module lines would land on Pi.Ka lines (4, 5, 6, 8, 12, 13, 16-21 and
23-26), and the UART would collide on 14. Usable with no conflict: I2C1 (2, 3), CE1 (7), MISO (9),
RXD (15), 22 and 27. SPI0 `SCLK`/`MOSI` (11, 10) can be shared through `pika serve`.

**Verdict:** connecting the lab board's GPIO path wholesale (switch at A, or the interface board)
while the Pi.Ka is fitted: **DO NOT** (§3 E1).

### 2.4 Vendor software that touches these pins

- **`/usr/share/.user/script/Vol_syn.py`** (the CrowPi2 volume sync): ALSA only. Every 0.5 s it
  runs `amixer get Master` and copies the value to PCM. It touches no GPIO. It runs as user `pi`
  (pid 986) and has been up since boot. *High* [S16, S17].
- **`/usr/share/.user/script/clear.py`** resets the lab board.
  - It sets BCM 18 (buzzer), 21 (relay), 27 (vibration) and 4 (DHT) as outputs and drives them
    low.
  - It streams WS2812 data on BCM 12 through `rpi_ws281x` (DMA/PWM).
  - It writes I2C 0x70 and 0x21, then calls `GPIO.cleanup()`.
  - Run while the Pi.Ka is configured, it would drive against FPAA1 IO5P, FPAA2 IO5N and
    FPAA3 IO5P, and drive `ACLK_REF`. **DO NOT** run it, or the vendor lessons, with the Pi.Ka
    fitted.
  - No autostart entry was found for it; it is probably called by the CrowPi2 launcher app.
    *High* [S16].
- **`/usr/share/.user/script/host.py`** builds a key exchange with an I2C device at 0x03 on
  bus 1; its writes are commented out. *High* [S16].
- **Lessons** in `/usr/share/.user/course/en/python/` hold the pin and channel numbers in §2.2.
  The MCP3008 wrapper is `Personal_heart_rate_doctor/code/MCP3008.py`: `spidev` bus 0, device 1,
  1 MHz, single-ended reads `[1, (8 + ch) << 4, 0]`. *High* [S16].

## 3. Wiring proposals between the Pi.Ka and the lab board

Rules that apply to every proposal:

- Never connect the lab board's GPIO path wholesale. Connect single signals with jumper leads.
- The Pi.Ka's IO5 lines stay Pi inputs: nothing may drive them [README; S1 p.25].
- FPAA pins see 0-3.3 V only: the absolute maximum is VSS − 0.5 V to VDD + 0.5 V [S7 §1.1].
- FPAA analogue signals are referenced to VMR = 1.5 V. Each pin may swing VMR ± 1.375 V
  (0.125-2.875 V); the differential maximum is ± 2.75 V [S7 §1.2, §1.5].
- Analogue FPAA outputs need at least 1 kΩ of load and at most 100 pF [S7 §1.5.5].
- IO pins used as digital outputs are specified into 10-50 kΩ and at most 50 pF up to 4 MHz,
  and their current must be limited to 3 mA [S7 §1.4.3]. Keep leads short and loads
  high-impedance.
- All grounds are common: the Pi, the Pi.Ka, the lab board and any USB device on the Pi.
- The Pi.Ka header pins stand up through the board (J9 is a stack-through header, §1.2). Okika
  probes IO5 on those pins with an oscilloscope (Quick Start Figure 3). Female jumper leads fit
  them.

### (a) Capturing real waveforms

**A1. A Raspberry Pi Pico as a USB ADC on the IO5 lines: SAFE TO TRY.**

- **What.**
  - Pico GP26/ADC0 (pin 31) to FPAA0 IO5P (Pi.Ka header pin 36), through 1 kΩ.
  - Pico GP27/ADC1 (pin 32) to FPAA0 IO5N (header pin 11), through 1 kΩ.
  - Pico AGND (pin 33) to Pi.Ka GND (header pin 34 or 39).
  - Optionally, GP28/ADC2 to FPAA0's VMR test point TP24 [S1 p.15], to read the 1.5 V reference.
  - The Pico takes USB from crowpi2.
- **Why.**
  - The RP2040 ADC gives 12 bits (8.7 ENOB) at 500 ksps, with DMA [S19]: 250 ksps per channel
    when sampling two.
  - That captures the 1 Hz-10 kHz rhythms that AARNN and AMES use with tens to thousands of
    samples per cycle. AMES can then show the chip's real waveform shape, amplitude and THD next
    to SPICE.
  - The Pi's own sampler only sees logic levels. Okika's 80-490 kHz oscillators get fewer than 4
    samples per cycle, and above 125 kHz they alias (use A4 for those).
- **Compatibility.**
  - The FPAA swing of 0.125-2.875 V fits the Pico's 0-3.3 V range (ADC_VREF is 3.3 V on the Pico;
    inputs must not exceed IOVDD [S19]).
  - The ADC input draws nothing at DC. The 1 kΩ limits current if a fault ever occurs, and
    isolates the lead's capacitance.
  - The Pi GPIO stays an input in parallel.
  - Differential value = IO5P − IO5N, sampled about 2 µs apart. That is negligible below
    10 kHz.
- **Risks.**
  - Firmware that set GP26-28 as outputs would drive the FPAA pins. The firmware must leave them
    as ADC inputs, with the digital input disabled [S19 §4.9].
  - Lead capacitance on a digital IO5 output: keep leads under 15 cm.
- **Steps.**
  1. Flash the Pico with a small capture firmware first. Rust (embassy-rp) is preferred: a
     triggered burst of up to about 100k samples into RAM, then sent over USB. A 500 ksps stream
     of 12-bit samples is close to the USB full-speed rate.
  2. With crowpi2 powered, plug the Pico's USB into crowpi2. Check that it enumerates, and that
     it reads about 0 V with its inputs open.
  3. With crowpi2 off, fit the three leads with their 1 kΩ resistors on the CrowPi2 breadboard.
     Double-check the header pin numbers against Quick Start Figure 2.
  4. Power on and let `pika serve` heal. Capture, and compare the frequency with `pika measure`.

**A2. ADS1115 on I2C1, for slow precise differential capture: SAFE TO TRY.**

- **What.** An ADS1115 module at 3.3 V on header pins 1 (3.3 V), 3 (SDA), 5 (SCL) and 9 (GND).
  AIN0/AIN1 (one differential pair) go to IO5P/IO5N through 1 kΩ each.
- **Why.** 16-bit true differential conversion at up to 860 SPS, with a PGA of ±256 mV to
  ±6.144 V [S21]. It suits 1-40 Hz rhythm amplitude and the shape of slow waves.
- **Compatibility.**
  - I2C1 is free with the Pi.Ka fitted (§2.3).
  - Addresses 0x48-0x4B do not clash with the lab board's 0x21, 0x5C or 0x70.
  - Use the ±4.096 V range for the ±2.75 V differential swing.
- **Risks.** Low. It is too slow above about 80 Hz.
- **Steps.** With power off, wire the four supply/bus leads and the two inputs. On power-up,
  check `i2cdetect -y 1` shows 0x48 only after the module is fitted. (`i2cdetect` writes
  quick-commands, so do not run it while the lab board's I2C devices are connected.)

**A3. The CrowPi2's own MCP3008: NEEDS VERIFICATION.**

- **What.** The ADC is on the lab board, on SPI0 CE1, which is free on the Pi.Ka.
  - Wire Pi.Ka header pins 19 (MOSI), 21 (MISO), 23 (SCLK), 26 (CE1) and a GND to the same
    numbered pins of the lab board's Pi-side GPIO connector, and nothing else.
  - Tie the lab board's pin 24 (the RC522's CE0) to 3.3 V through 10 kΩ, so that the RFID reader
    never drives MISO.
  - Switch at A.
  - FPAA IO5 goes through 1 kΩ to a free ADC channel on the "I/O/ADC" expansion port.
- **Why.** It is already present and costs nothing. It has 10 bits; the datasheet allows 75 ksps
  at 2.7 V and 200 ksps at 5 V [S18]. From `spidev`, one transfer per sample gives roughly
  10-20 ksps, which is enough for rhythms below about 1 kHz.
- **Verify first.**
  1. Where the lab board's Pi-side connector is, and whether single pins can be reached without
     the interface board.
  2. That the MCP3008 runs at 3.3 V. At 5 V its output on MISO would be 5 V into the Pi, which
     the Pi cannot take [S8].
  3. Which channels the expansion port carries (ch7 is used by the heart-rate lesson).
  4. That the unconnected module inputs (relay, buzzer drivers) stay off when their Pi-side pins
     float.
  5. **Software:** `pika serve` holds the board lock for its whole lifetime and sends streams with
     CE0 held low by GPIO. A CE1 transfer from another process between `pika`'s CE0-low and its
     `write()`, or between its spidev chunks, would clock the ADC command into the FPAAs.
     - The ADC must therefore be read by `pika serve` itself (a new `adc` operation, §4), never
       by a separate process.
- **Risks.** MISO contention if the RC522 is selected, and the bus timing above.

**A4. USB instrument for the full band (80-490 kHz): SAFE TO TRY.**

- **What.** An ADALM2000 has two differential inputs, 12 bits and 100 MSPS (25 MHz bandwidth),
  with ±2.5 V and ±25 V ranges and 1 MΩ ∥ 30 pF inputs [S22]. Use 1+ to IO5P, 1− to IO5N and
  ground to GND. A sigrok-supported USB scope is a cheaper 8-bit alternative.
- **Why.** It sees the true differential output of Okika's oscillators and comparators. It can
  also check the clock (ACLK at a J10/J12-side test point) and the NEXT-link signals on a stack
  (§1.8).
- **Risks.** Low; the inputs are high impedance. Run it from crowpi2 via its open-source tools
  (libm2k/Scopy).

### (b) Lab-board sensors as AARNN sensory inputs

**B1. Light, temperature and tilt into AARNN through the Pi, not the FPAA: SAFE TO TRY.**

- **What.**
  - I2C1 (pins 3/5 plus GND) from the Pi.Ka header to the lab board's I2C expansion port or its
    Pi-side pins 3/5. This gives the BH1750 light sensor (0x5C), and on V2.0 units the DHT20
    temperature and humidity sensor (its interface and address are not checked).
  - Pi pin 15 (GPIO22) to the tilt sensor.
- **Why.**
  - Slow drives for the neuromodulator and homeostat work: light, heat and activity.
  - A proprioceptive tilt input for embodied tests.
  - No FPAA pin is involved.
- **Compatibility.** All three lines are FREE (§2.3). Both sides are 3.3 V logic, since the lab
  board's I2C devices are read directly by the Pi in the vendor lessons [S16]. The Pi has fixed
  pull-ups on GPIO2/3 [S8].
- **Steps.** Power off; wire SDA, SCL and GND (and GPIO22 for tilt); switch A only if those pins
  are reached through the board's Pi-side connector with nothing else connected (see A3,
  verification point 1).

**B2. A joystick or potentiometer into an FPAA input through a Rauch filter: NEEDS VERIFICATION.**

- **What.**
  - A 3.3 V potentiometer or joystick wiper goes to Rauch input J1 pin 1 (IN+) of FPAA0.
  - Pin 3 (IN−) goes to a 1.65 V mid-rail, made from two 10 kΩ resistors across the Pi's 3.3 V.
  - Pin 2 is GND. Turn the SW2 Rauch switches on [S1 pp.10-11, 14].
  - Use a separate 3-pin joystick or potentiometer module on the breadboard. Use the lab board's
    own joystick only if its wiper can be reached without soldering.
- **Why.** A continuous 2-D analogue sense entering the analogue fabric directly (an analogue
  front end for a sensory layer), with no ADC in the loop.
- **Compatibility.**
  - The Pi.Ka's Rauch filters have gain 1, a 23 kHz corner and Q 0.73 [S1 p.10].
  - The input resistors are 10 kΩ (R1/R4) [S1 p.14], so drive them from a source of 10 kΩ or
    less: a 1-10 kΩ potentiometer, or buffer it.
  - With IN− at 1.65 V the differential swing is ±1.65 V, inside the ±2.75 V maximum
    [S7 §1.5.1; S9].
- **Verify first.**
  - The FPAA design must turn on that IO cell's input amplifier: "the FPAA must be configured to
    activate the filter circuitry" [S1 p.11].
  - Our decoder cannot write IO-cell bytes (banks 01/02 are undecoded, README), so the design must
    come from Okika's tool.
  - The cell must not be an output.
- **Risk.** Slight over-range at the potentiometer's ends; harmless (inside the absolute maximum)
  but clips.

**B3. Microphone into a Rauch input (an auditory front end): NEEDS VERIFICATION.**

- **What.** An electret microphone preamp module powered at 3.3 V, AC-coupled into J1 pin 1, with
  pin 3 tied to ground as AN303 describes for a ground-referenced input [S9]. Scale the gain so the
  peak stays inside ±1.375 V.
- **Why.** This is the classic FPAA filter-bank use: band-pass channels feeding AARNN's auditory
  layers.
- **Notes.**
  - The lab board's sound sensor gives only a comparator output on GPIO24, which is a conflict
    pin. Its analogue node is not brought out, so use a separate module.
  - Verify the same IO-cell design point as B2.

**B4. DO NOT feed lab-board digital outputs straight onto FPAA pins**, including PIR, touch, IR and
ultrasonic ECHO, and never connect a 5 V sensor output to any Pi.Ka pin. Some lab-board modules
may run at 5 V; that has not been checked. The FPAA absolute maximum is VDD + 0.5 V, about 3.8 V
[S7 §1.1].

### (c) Actuators and indicators

**C1. The Pi reads IO5 and drives free lab-board outputs: SAFE TO TRY.**

- **What.**
  - Pi GPIO27 (pin 13) to the vibration motor.
  - I2C1 to the LCD1602 (0x21) and the 7-segment display (0x70).
  - `pika serve` or the gateway reports rhythm, band and status; a small Rust client writes them
    to the displays and pulses the motor on a chosen rhythm phase.
- **Why.** A live indicator of what the FPAAs are doing, and a haptic output for embodied loops.
  The FPAA never drives a load.
- **Compatibility.** All FREE pins. The Pi drives only 27 (§2.3).
- **Steps.** As in B1, plus GPIO27.

**C2. An LED on a spare FPAA digital output, through a buffer: NEEDS VERIFICATION.**

- **What.** On an FPAA output pin at J10 or J12 that the design sets as a digital comparator
  output, fit a 3.3 V logic buffer (for example a single 74LVC1G125, powered from the Pi's 3.3 V)
  or a small N-MOSFET. That device drives the LED through its own resistor.
- **Why.** The rhythm is visible directly at 1-10 Hz, with no Pi in the loop.
- **Compatibility.** The datasheet specifies these pins into 10-50 kΩ and asks for the current to
  be limited to 3 mA [S7 §1.4.3]. A CMOS buffer input meets that; an LED hung directly on the pin
  does not.
- **Verify first** that the loaded design really drives that pin as a digital output. Do not add
  loads to the IO5 lines that the Pi is reading.

**C3. DO NOT drive the relay, buzzer, servo, stepper, motor or RGB matrix from FPAA outputs**, and
do not run the vendor `clear.py` or the lessons (§2.4). These loads exceed the FPAA's output limits,
and every one of their pins is a conflict pin.

### (d) Clock and sync for several boards

**D1. Each board on its own 16 MHz oscillator (SEL = 00): SAFE TO TRY.** This is the default today.

- In a vertical stack, GPIO14 enables all the oscillators together, so the boards run on
  independent clocks.
- This is fine for independent rhythms per chip.
- It is a problem for analogue signals passed between boards (§1.6): two switched-capacitor
  clocks a few ppm apart beat against each other.
- It is also a problem for experiments that need exact frequency ratios across boards, for example
  phase interplay between assemblies.

**D2. All boards on the Pi's GPCLK0 (SEL = 11): NEEDS VERIFICATION.**

- **What.** No wiring is needed in a vertical stack: GPIO4 reaches every board's clock mux through
  the header.
- **Why.** One time base for all chips. Frequency ratios across boards become exact, and the
  boards stay phase-coherent.
- **Verify first.**
  1. Whether GPCLK0 can produce an ACLK with a 45-55 % duty cycle and low jitter [S7 §1.3]. A
     fractional (MASH) divider adds jitter. If 16.000 MHz is not an integer divide on the Pi 4,
     run at the nearest integer divide and tell the software the real ACLK (§4).
  2. The edge quality at the top board, with an oscilloscope (A4). AN310 warns about unbuffered
     clock lines and reflections [S5 §4.1].
  3. The lab board's DHT11 must not be wired to GPIO4.
- **Software.** The crate selects SEL = 11 (`ClockSource::PiGpclk0`) but does not program GPCLK0.
  `/dev/gpiomem` does not expose the clock manager. Okika's sample shows the GPCLK0 mapping with
  pigpio [S1 p.7].

**D3. An external 16 MHz oscillator with a 1:N buffer into each board's TP1 (SEL = 10): NEEDS
VERIFICATION.**

- **What.** One oscillator, a low-skew buffer such as TI's CDCLVC11xx (the part AN310 suggests
  [S5 §4.1]), and one output per board through a series resistor to that board's TP1. The common
  `SEL` header pins put every board on TP1.
- **Why.** Exact 16 MHz, phase-coherent, independent of the Pi.
- **Verify** the TP1 location and ground on each board. Ask Okika whether TP1 expects 3.3 V CMOS
  (very likely: it goes straight to a TMUX1104 input).

**D4. Chained clock over J13→J11 (SEL = 01): NEEDS VERIFICATION, and needs rework.**

- **What.**
  - Fit the `NEXT_ACLK_REF` resistor on each upstream board; it is drawn as not fitted (§1.2).
  - Select 01 on the downstream boards.
- **Limitation.** In a vertical stack, SEL comes from shared header pins, and board 1 has no PREV
  clock. This option therefore suits only ribbon-only chains, where it also fixes the clockless
  downstream board problem (§1.3).

### (e) Things not to do

- **E1. DO NOT** connect the lab board's whole GPIO path (switch A, or the interface board on the
  same header) while the Pi.Ka is on the Pi. See §2.3: it would fight `RESET_B`, `ACTIVATE`,
  `CFGFLG_B`, `ERR_B`, the clock select and every IO5 line.
- **E2. DO NOT** stack unmodified Pi.Ka boards. Each board's FPAA0 then acts as chip 1, so every
  board loads the same frames, and IO5 is guaranteed to have conflicting drivers [S1 p.25].
- **E3. DO NOT** let more than one board drive any IO5 position [S1 p.25]. In practice, until
  per-board IO5 designs exist, only board 1 may run Okika's samples.
- **E4. DO NOT** use the lab board's RC522 RFID reader while the Pi.Ka is on CE0.

## 4. Software changes needed for N stacked boards

These apply to an Okika chain, either a vertical stack or ribbon-only. Files are in
`crates/aarnn-an231` unless stated otherwise.

1. **The control pins do not change** (`src/pika.rs`, `pins`).
   - The chain is one SPI target with one `RESET_B`, one `CE0` and one set of status lines.
   - No per-board pin set is needed and none exists. The board has no per-board CE, address
     jumper or GPIO enable.
2. **Keep the host lock.**
   - `/run/lock/aarnn-an231-pika.lock` (`LOCK_PATH`) stays one lock per host, because one chain
     is one bus with one reset.
   - Separate chains on one Pi would need separate CS, `RESET_B` and status lines. The Pi.Ka does
     not route these, so that needs rework. Put further boards on further hosts instead, behind
     the fpaa-gateway. That also limits how much one heal or error resets.
3. **Compose a 4N-chip primary stream** (`src/config.rs` plus a new `pika compose`). It
   concatenates the per-board `.ahf` frames in chain order: board 1 FPAA0-3, then board 2 FPAA0-3,
   and so on. It must:
   - **Renumber `ADDR1` to 1..4N.** Okika's samples use 1-4 on every board
     (`tests/data/okika_4osc*.ahf`).
   - **Set PULLUPS (CONTROL bit 6) on one chip only** [S5 §3.1].
     - Okika's 4-chip samples set it on all four chips (`C1`).
     - `ACTIVATE` and `CFGFLGb` can sink only 1.8-3.7 mA, against internal pull-ups of
       3.5-8.4 kΩ each [S7 §1.4.5]. With 4N pull-ups a single chip may no longer pull `CFGFLG_B`
       low when it claims an update.
     - Test the one-pull-up variant on the current single board first, as a software-only change.
   - **Keep short error pulses (CONTROL bit 5 = 0)**, as Okika's files already do
     [S1 p.10; S24]. A bad update then resets one chip locally instead of the whole chain
     [S5 §3.1]. Verify this on 2 boards.
   - **Refuse anything else:** duplicate addresses, a chip count other than 4N, or more than one
     board declared as owning an IO5 position. A chip left unconfigured holds the shared
     `ACTIVATE` low [S5 §3.1], so a 4-chip stream on a 2-board chain would leave board 1 inactive
     as well.
4. **Map each chip to its board and position, and know which chips have a probe**
   (`src/pika.rs` `pins::IO5`, `src/control.rs`, `src/bin/pika.rs`).
   - Chip c = 4·board + position.
   - `pins::IO5` becomes a probe lookup that returns IO5 pins only for the board that owns that
     position (configuration: `io5_owner[position] = board`).
   - Every caller of `pins::IO5.get(chip)` must handle a chip with no probe by returning a clear
     error. Those callers are `measure`, `osc`, `duty`, `calibrate`, `sweep` and `latency`.
   - Such chips can run `band`/`rhythm` open loop, or be measured by an ADC (A1 or A3) once that
     path exists.
   - Ribbon-only boards have no probe at all.
5. **Make ACLK a recorded value, not a constant** (`src/cam.rs` `PIKA_ACLK_HZ`, used in
   `src/control.rs`).
   - Store `aclk_hz` and the clock source in `BoardState` (`src/manager.rs`).
   - Program GPCLK0 when D2 is chosen. This needs the clock-manager registers, which means root
     and `/dev/mem`, or a kernel clock consumer.
   - `service.rs` hard-codes `ClockSource::Local16MHz` when it programs or heals; it should use
     the recorded source.
6. **Extend the state record** (`src/manager.rs`).
   - Add `boards`, `aclk_hz`, `clock_source` and `io5_owner`, and bump the schema version.
   - `chips` is already a list sized from the stream, and `caps.json` and `avoided` are keyed by
     chip, so they carry over.
7. **Heal and timing** (`src/service.rs`, `src/control.rs`).
   - A heal resets all 4N chips and replays N × about 450 bytes: about 1 ms per board at 4 MHz,
     plus about 55 ms of auto-null. That is still well inside the 30 s backoff.
   - The fast-update status check waits a fixed few system-clock periods. The shared open-drain
     lines charge more slowly as chips and translators are added, so make the settle time
     configurable and measure it on 2 boards.
   - Keep `SCLK` at 4 MHz or below for N > 2 until the buffered link has been checked with a
     scope. The 74AHCT86 at 3.3 V is an open question (§1.8).
8. **Arbitrate SPI0** (`src/service.rs`).
   - Any other device on SPI0 (the MCP3008 on CE1) must be read by `pika serve` itself, through a
     new `adc` operation run between streams.
   - Another process cannot take the lock while `pika serve` runs, and must never put traffic on
     the bus while CE0 is low (§3 A3).
9. **API and callers.**
   - `pika serve` `status`: report `boards`, `chips` and, for each chip, its board, position and
     whether it has a probe.
   - `program`: check the chip count.
   - The gateway and orchestrator (branches feat/fpaa-distributed and feat/fpaa-orchestrator,
     PR #71):
     - list 4N chips (`FpaaSlot { chip, cab }` already scales);
     - allow `measure` only on chips with a probe;
     - treat a heal as making every slot on the host unusable at once.
   - The swarmhpc `pika_serve` role passes the new flags (`--boards`, `--io5-owner`, `--aclk-hz`).
   - The legacy `fpaa/okika/common/pika_loader.py` assumes 4 chips. Retire it or update it.

## Sources

| # | Source | Date |
| --- | --- | --- |
| S1 | Okika Technologies, "Okika Pi.Ka Board Python Programming Quick Start Guide" (Rev 4 PCB; schematic pp. 13-24; chaining and stacking p. 25). https://okikadevices.com/cdn/shop/files/Okika_PiKa_Python_Programming_Quick_Start.pdf, also in https://github.com/okikajre/pikapy (MIT-0) | revision 5 Feb 2025 (repo commit ba2e586, 5 Feb 2025) |
| S2 | okikajre/pikapy `spitest.py` (MIT-0), https://github.com/okikajre/pikapy | 5 Feb 2025 |
| S3 | Okika Devices, "OTC2310K04-PIKA Raspberry Pi HAT with 4 AN231E04 Chips", https://okikadevices.com/products/otc2310k04-pika-raspberry-pi-hat-incorporating-4-an231e04-chips | fetched 5 Dec 2026 |
| S4 | Okika Devices, "OTC2310K04-PIKA Pi HAT with 4 FPAAs – FlexAnalog", https://okikadevices.com/collections/otc2310k04-pika-raspberry-pi-hat-incorporating-4-an231e04-fpaas | page copy of May 2026, retrieved 4 Dec 2026 (a live fetch on 5 Dec was rate-limited) |
| S5 | Okika Devices, "App Note 310: Addressing Multiple FPAAs Using an SPI Interface", https://cdn.shopify.com/s/files/1/0568/0260/7162/files/FlexAnalog-AN310-Addressing_Multiple_FPAAs.pdf?v=1742515382 | © 2025 (uploaded March 2025) |
| S6 | Raspberry Pi Ltd, "Raspberry Pi HAT+ Specification", https://datasheets.raspberrypi.com/hat/hat-plus-specification.pdf | build 5 Dec 2024 |
| S7 | Okika Devices, "AN231E04 Datasheet Rev 2.1" (AN231E04DSv2.1), okikadevices.com | copy retrieved 4 Dec 2026 |
| S8 | Raspberry Pi Ltd, "Raspberry Pi hardware" documentation (power supply; 40-pin GPIO header), https://www.raspberrypi.com/documentation/computers/raspberry-pi.html | fetched 5 Dec 2026 |
| S9 | Okika Devices, "App Note 303: Interfacing Analog Signals to FlexAnalog FPAAs", https://cdn.shopify.com/s/files/1/0568/0260/7162/files/FlexAnalog-AN303-Interfacing_Analog_Signals.pdf?v=1742515381 | © 2025 |
| S10 | Elecrow, "CrowPi2 User Manual V1.4". The original URL https://www.elecrow.com/download/product/SER35002P/CrowPi2_User_Manual_V1.4.pdf returned 404 on 5 Dec 2026; read from http://web.archive.org/web/20251124002108/https://www.elecrow.com/download/product/SER35002P/CrowPi2_User_Manual_V1.4.pdf | 2021 (PDF dated 16 May 2022); archived 24 Nov 2025 |
| S11 | Elecrow, "CrowPi 2 User Manual V2.0", https://www.elecrow.com/download/product/SER35002P/CrowPi2_User_Manual_V2.0.pdf, read from http://web.archive.org/web/20250908213659/https://www.elecrow.com/download/product/SER35002P/CrowPi2_User_Manual_V2.0.pdf | PDF dated 24 Feb 2025; archived 8 Sep 2025 |
| S12 | Samtec, "FFSD - .050" Low Profile Tiger Eye IDC Ribbon Cable Assembly", https://www.samtec.com/products/ffsd; FTSH mating per https://uk.rs-online.com/web/p/ribbon-cable-assemblies/1800016 | searched 5 Dec 2026 |
| S13 | Elecrow forum, "CrowPi2 hardware introduction" (user tony), https://forum.elecrow.com/discussion/29/crowpi2-hardware-introduction | Feb 2021 |
| S14 | Elecrow forum, "How can I know all the information of CrowPi2 on-board modules?" (user tony), https://forum.elecrow.com/discussion/85/how-can-i-know-all-the-information-of-crowpi2-on-board-modules | Apr 2021 |
| S15 | Elecrow, "CrowPi2 modules information.xlsx" (attachment to S14), https://forum.elecrow.com/uploads/927/50PHWSA2FYC9.xlsx | Apr 2021 |
| S16 | CrowPi2 vendor software on crowpi2, read only: `/usr/share/.user/script/{Vol_syn.py,clear.py,host.py}`, `/usr/share/.user/course/en/python/*/` (lessons, including `Personal_heart_rate_doctor/code/MCP3008.py`), `/usr/share/.user/account/*/python/RGB_LED_distance_rainbow.py` | read 5 Dec 2026 |
| S17 | crowpi2 live state, read only: `pinctrl get 0-27`, `gpioinfo`, `/boot/firmware/config.txt`, `ps` (Raspberry Pi 4B rev 1.4, kernel 6.12.75) | 5 Dec 2026 11:40 UTC |
| S18 | Microchip, "MCP3004/3008 2.7V 4-Channel/8-Channel 10-Bit A/D Converters with SPI Serial Interface", DS21295D, https://ww1.microchip.com/downloads/en/DeviceDoc/21295d.pdf | 2008 |
| S19 | Raspberry Pi Ltd, "RP2040 Datasheet" §4.9, https://datasheets.raspberrypi.com/rp2040/rp2040-datasheet.pdf, and "Raspberry Pi Pico Datasheet", https://datasheets.raspberrypi.com/pico/pico-datasheet.pdf | builds of 19 Nov 2026 |
| S20 | Circuit Cellar, "Raspberry Pi DAQ HAT Can Stack Eight High" (MCC 152: "configurations of up to eight boards", "onboard jumpers identify each board"), https://circuitcellar.com/tech-news/product-news/raspberry-pi-daq-hat-can-stack-eight-high/ | 4 Feb 2019 |
| S21 | Texas Instruments, "ADS1115" product page (ADS111x datasheet Rev E), https://www.ti.com/product/ADS1115 | datasheet Dec 2024; fetched 5 Dec 2026 |
| S22 | Analog Devices ADALM2000: Mouser product page https://www.mouser.com/adi-adalm2000/ and reference manual https://analogdevicesinc.github.io/documentation/tools/m2k/users/reference_manual.html | searched 5 Dec 2026 |
| S23 | Texas Instruments, "SN74AHCT86" product page (4.5-5.5 V; datasheet Rev P), https://www.ti.com/product/SN74AHCT86 | datasheet Oct 2023; fetched 5 Dec 2026 |
| S24 | This repository: `docs/an231/README.md`; `crates/aarnn-an231/src/{pika.rs,cam.rs,control.rs,manager.rs,service.rs}`; `crates/aarnn-an231/tests/data/okika_4osc*.ahf` | main at 42807f8 |
