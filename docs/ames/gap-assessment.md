# AMES gap assessment: FPAA acceleration in aarnn_rust

Date: 4 December 2026. Scope: the AARNN Morphoelectrical Synthesis (AMES)
architecture (owner's proposal of 3 December 2026), measured against
`origin/main` at `e38fd7e` and against this PR (`crates/aarnn-ames`).

Status labels used throughout:

- **VERIFIED**: read in a primary vendor document.
- **SECONDARY**: from vendor slides, a distributor page or a paper.
- **DERIVED**: arithmetic on verified numbers.
- **ASSUMED**: no source was found. It is a placeholder that measurement must replace.
- **SIMULATED**: produced by the AMES models, not by hardware.

## Update, 5 December 2026: the board is up

The findings below describe 4 December. Since then (`crates/aarnn-an231`,
`docs/an231/README.md`):

- **There is an FPAA execution path.** The Pi.Ka on crowpi2 is programmed from
  Rust (`pika program`): Okika's 4-oscillator configuration loads in 0.94 ms of
  stream and the chips activate. Finding 3 no longer holds; the board was only
  held in reset because nothing drove RESET_B.
- **Live reconfiguration works.** Update frames change a running CAM without a
  reset: about 25 us host-to-effect at 32 MHz SPI, applied within one output
  period. AMES can use these measured figures with `ames --device pika-measured`
  (status `measured`); the datasheet profile stays the default.
- **Part of the CAB bit layout is decoded on hardware.** The sine oscillator CAM
  (capacitor codes in CAB bank A) and the Clock0 divider (bank 00 byte 7); the
  oscillator tunes live from 500 Hz to 300 kHz within 0.3 % in closed loop.
  Routing and I/O-cell bits are still unknown, so AMES circuits still need the
  vendor tool for their structure.
- **Measurement** of each chip's IO5 outputs (frequency and duty, about
  14 MS/s GPIO sampling) replaces "no measurement path" for oscillatory signals.
  An on-chip comparator works as a slow ADC: at a known threshold its duty gives
  a sine's peak (`Comparator::sine_peak_from_duty`), which already mapped the
  oscillator's amplitude bytes. Arbitrary membrane trajectories still need an
  external ADC.
- **Rhythms.** With the system prescaler (bank 00 byte 9) and Clock0 decoded, one
  oscillator tunes live and closed loop from 1 Hz to 400 kHz (delta, theta,
  alpha and gamma within 0.5 %), so AARNN resonance experiments can use physical
  oscillators at biological rates.

- **The first hardware-in-the-loop phenotype: rhythm generators (MEASURED).**
  `ames experiment rhythm` drives one Pi.Ka oscillator through `pika serve` over
  the EEG bands, delta to gamma. For each band:
  1. One CAB clock is set that covers the whole band.
  2. Three training frequencies are tuned closed loop.
  3. Four held-out frequencies, never used for training, are set open loop and measured.
  4. A burst of updates is timed.

  Results on FPAA0 (raw reports in `docs/ames/results/rhythm-2026-12-05/`):

  | | Held-out open loop, mean / max error | Bands passing (2 % open, 0.2 % closed) |
  | --- | --- | --- |
  | Model only | 0.50 % / 2.30 % | 2 of 5 |
  | With per-code capacitor calibration (two runs) | 0.33-0.38 % / 0.79-0.99 % | 3-4 of 5 |

  The bands that fail miss only the 0.2 % closed-loop criterion, which sits
  below the measurement's own repeatability at those rates (0.14-0.21 % s.d.).
  The spread between the two calibrated runs is of the same size. Updates take
  53-107 us on the bus, and a local client sustains 885 per second.
  - Functional equivalence: rhythm *frequency* only.
  - Biological fidelity: not established. A sinusoid is not a spiking rhythm
    generator: waveform, phase response and bursting were not compared.
  - Two hardware facts came out of the experiment: the capacitor-array mismatch
    (binary-weighted steps, about 2 % at the coupling MSB) and an open issue,
    stalled update frames on prescaled clocks, which the service now heals around.
    Both are recorded as Measured facts (`ames --device pika-measured device`).

## Update, 9 December 2026: measured filters and the slow-clock floor

The `pika-measured` profile now carries what the routing probes measured on
crowpi2 on 5 and 7 December ([docs/an231/routing.md](../an231/routing.md)):

- the FilterBilinear low-pass law (gain Cin/Cout, tau (2 Cint + Cout) / (2 Cout f));
- the OscillatorTriSqr integrator law (44 points, 0.33 % mean);
- the host-written LUT reaching a filter (gain within 0.9 %);
- a **CAB clock floor of 250 Hz instead of the datasheet's 1 kHz**. The filter
  followed its model down to 250 Hz with tau up to 1.02 s, and no leak showed.
  (A later run moved the floor to 62.7 Hz; see "Update, 9 December 2026
  (evening)" below.)

Effect on the first experiment's structures (held-out split, mismatch seed 1,
`ames evaluate --budget full --heldout --variant b|c --device ...`, SIMULATED).
The bio and func columns are the worst normalised error; 1.0 is the limit:

| Structure, device | Clock violations | bio | func | Gamma mean / min | Rate | F-I | Adaptation | Dendritic integration | PRC |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| (b) datasheet (1 kHz floor) | 12 plateau stages + 24 clamped coefficients | 3.39 | 1.12 | 0.71 / 0.55 | 0.067 | 0.089 | 0.023 | 0.180 | 0.339 |
| (b) pika-measured (250 Hz floor; the same with 62.7 Hz) | none | 3.53 | 1.11 | 0.66 / 0.56 | 0.030 | 0.018 | 0.052 | 0.179 | 0.353 |
| (c) either profile | none | 5.31 | 0.28 | 0.90 / 0.89 | 0.053 | 0.126 | 0.049 | 0.378 | 0.531 |

- **The dendritic plateau now fits in real time.** The 350 ms stage gets a clock
  of about 490 Hz instead of being clamped to 1 kHz with out-of-range
  coefficients. The firing-rate response improves: F-I error falls from 0.089
  to 0.018 and rate error from 0.067 to 0.030.
- **No verdict changes.** The all-analogue neuron still fails biological
  fidelity: spike coincidence is at 2.2x tolerance, the perturbation response at
  3.5x and dendritic integration at 1.2x. Its functional verdict stays at the
  limit. The hybrid's slow stages run on the FPGA, so it is unaffected.
- **The clock planner now costs some accuracy.** It gives each integrator the
  slowest admissible clock. With the lower floor, the 200 ms threshold
  adaptation also runs slower, and its error rises from 0.023 to 0.052. The
  genome's oversampling gene can trade this back.

The full first experiment was then re-run on the measured device
(`ames experiment first --device pika-measured`, 1430 s, SIMULATED; the searches
use the same seeds and budgets as the datasheet run). Earlier the experiment
ignored `--device` and always used the datasheet profile; this branch fixes that.

| Variant (held-out) | Datasheet: Gamma mean / min | Measured: Gamma mean / min | Datasheet: time scale | Measured: time scale | Measured: biological failures |
| --- | --- | --- | --- | --- | --- |
| (b) all analogue, 28 chips | 0.77 / 0.72 | 0.79 / 0.76 | 1 | 1 | coincidence 1.22x, adaptation 1.30x (datasheet: coincidence 1.38x, rate 1.21x, adaptation 1.26x) |
| (c) hybrid, 4 chips + FPGA | 0.80 / 0.76 | 0.80 / 0.76 | 1 | 1 | unchanged |
| (d-bio) search, 4-chip budget | 0.33 / 0.23 | 0.33 / 0.16 | 0.76 | 1.00 | coincidence 4.23x, dendritic integration 4.67x, perturbation 3.74x, and 3 more |
| (d-func) search, 4-chip budget | 0.11 / 0.08 | 0.31 / 0.16 | 0.011 | 0.056 | functional verdict still fails |
| (d-bio-64) search, 64-chip budget | 0.28 / 0.16 | 0.41 / 0.38 | 0.72 | 1.00 | coincidence 3.09x, dendritic integration 7.45x, perturbation 3.64x, and 3 more |

- **The all-analogue neuron moves closer to biological fidelity.** Its rate
  error is now inside tolerance. Spike coincidence (1.22x) and adaptation
  (1.30x) are the two remaining failures. Its functional verdict passes.
- **The reduced biological circuits now run in real time.** With the 250 Hz
  floor, both biological searches settled on time scale 1.0 instead of 0.72-0.76.
  (The searches have not been re-run with the 62.7 Hz floor.)
- **The searches still find nothing feasible.** No point in the last
  generation of any search met the I/O budget and an acceptance constraint
  (best biological 3.43-3.55, best functional 1.58-1.65). The 64-chip
  biological search improved from Gamma 0.28 to 0.41, and the functional
  search from 0.11 to 0.31, but both still fail. I/O cells, not clocks, bind the reduced structures.
- **Verified capacity does not change.** The biologically faithful capacity of
  one AN231E04 for this neuron is still zero (simulated). The hybrid remains
  an infeasible upper bound of 0.25 neurons per chip.

## Update, 9 December 2026 (later): the full neuron fits, functionally

I/O cells were the binding constraint (headline 4). Three changes to the estimator and generator remove it in simulation (details in [first-experiment.md](first-experiment.md), "Update, 9 December 2026"):

- an I/O-aware partition that repairs first-fit packing with moves and swaps;
- FPGA pre-sum, so one DAC channel carries all the FPGA inputs of an analogue block;
- a time-multiplexed FPGA model (ASSUMED iCE40 UP5K class) in place of 200 dedicated LUTs per block.

The first experiment was re-run on both device profiles (SIMULATED):

- **The hybrid neuron fits on 6 chips and one FPGA**, at 38 % of the assumed FPGA, on both profiles. It is functionally equivalent on held-out stimuli: **0.167 neurons per AN231E04, the first verified functional capacity**, at 1.03 W in real time. It is not yet robust (4 of 5 device instances pass; worst minimum Gamma 0.58 against 0.60). With dedicated FPGA regions it would need 7.7 FPGAs and would not fit.
- **The all-analogue neuron fits on 38 chips on the measured profile.** On the datasheet profile its only violation is the 1 kHz clock floor.
- **The 64-chip biological search found feasible circuits that pass on the training split** (bio mismatch 0.72 measured, 0.98 datasheet). None passed on held-out stimuli; the best failed by 1.34x (13 chips, Gamma 0.84).
- **Biologically faithful capacity is still zero.**

## Update, 9 December 2026 (evening): the clock floor moves to 62.7 Hz

A second slow-clock run on crowpi2 took the same FilterBilinear probe to 125 Hz
and 62.7 Hz CAB clocks, where Cout 1 and Cint 255 give tau 2.04 s and 4.07 s
([docs/an231/routing.md](../an231/routing.md), "Slower CAB clocks"):

- **The peak ratios held.** There were 24 comparisons from 250 Hz down: mean
  0.21 %, max 0.51 %, all inside the comparator's clock quantisation.
  `PIKA_MEASURED_CAB_CLOCK_MIN_HZ` is now 62.7 Hz (SYS1 prescaler 250, Clock0
  255), and `--device pika-measured` uses it.
- **A small slow-clock effect in the level, then timed: no leak of that size.**
  - The chain's level fell 0.68 ± 0.13 % at 62.7 Hz against 250 Hz (0.16 ± 0.13 %
    at 125 Hz). Read as a leak across the filter's integrator, that would be about
    13 Cout units x Hz, and tau at Cout 1 about 17 % shorter at 62.7 Hz.
  - The same evening the filter's phase was timed at Cout 1 and 2 against the design,
    on 1 kHz, 250 Hz, 125 Hz and 62.7 Hz clocks ([routing.md](../an231/routing.md),
    "The slow-clock leak, timed").
  - The leak is G = 2 ± 2 Cout units x Hz (MEASURED, CAB4 of chip 0, SoC 53-56 C).
    13 is excluded: that leak would have moved the Cout 1 lag by 4.7 degrees on
    62.7 Hz, and the measured move was under 1 degree.
  - So tau at Cint 255, Cout 1 (4.07 s on 62.7 Hz) is within 3 ± 3 % of the model,
    about 0.8 % per second of tau. The gain law held within 0.7 % on 125 Hz-1 kHz.
  - AMES now lists the leak as a Measured fact (`ames --device pika-measured
    device`). It does not model it, since it is within the capacitor quantisation
    of a 1-2 unit Cout.
  - Still open: what made the level fall (possibly the 62.7 Hz readout's clock
    quantisation), and how the leak depends on temperature, the chip and the other
    CABs.
  - One more hardware finding: on chip 0 an oscillator in CAB3 stops below 250 Hz,
    while the same codes in CAB2 or CAB4 run to 62.7 Hz. A slow-clock kernel's
    oscillator belongs in CAB2 or CAB4.
- **The first experiment's structure (b) does not change.**
  - Re-running `ames --device pika-measured evaluate --budget full --heldout
    --variant b --seed 1` with the new floor gives the table row above to every
    digit (SIMULATED).
  - This neuron's slowest stage, the 350 ms plateau, needs 490 Hz at time scale 1,
    so the planner never uses a floor below 250 Hz.
  - The searches and the full experiment were not re-run.
- **Where the lower floor matters.** Kernels with tau beyond about 1 s now fit one
  capacitor ratio in real time, within a few per cent at the measured leak: STP
  recovery, a 1.2 s kernel (about 1 %) and 2 s homeostasis (about 1.6 %).

## 1. Headline findings

1. **Before this PR, aarnn_rust had no FPAA execution path.**
   - `src/fpaa.rs` probes for a Pi.HAT or USB transport, validates Okika manifests and `.ahf` fingerprints, runs host-side sample tests and reports requested versus effective routes.
   - It is called only at startup, from `src/main.rs:3485` and `src/ui.rs:4576`. `src/runner.rs` has no FPAA reference at all.
   - Every AARNN kernel runs in software. `fpaa/README.md` says so ("does not yet provide a live analog execution path").
2. **Nothing in the repository can produce an FPAA configuration.**
   - No `.ahf` image exists anywhere (`find fpaa -name '*.ahf'` returns nothing).
   - The bridge's programming entry point, `aer_fabric_bridge/src/hardware/pika.rs:93` (`configure_fpaas`), is a stub that only logs.
   - The Okika manifests describe intended analogue stages, not CAM netlists.
3. **One physical FPAA board is in the estate but is not usable today.**
   - The site inventory lists `pika-host`: a CrowPi 2 (Raspberry Pi 4) with an Okika FPAA on SPI ("awaiting configuration").
   - Read-only checks on 3 December found the bridge service failed since 13 November.
   - The bridge is configured with mock SPI/GPIO back ends and `force_software_fallback = true`.
   - There is no `.ahf` file and no runtime state on the board. See section 2.
4. **The AN231E04 is a small device, and its I/O cells are the binding constraint.**
   - It has 4 CABs, 8 general op-amps, 4 comparators, 4 SARs, 32 eight-bit capacitor banks, 1 LUT and 7 I/O cells.
   - In the AMES first experiment, both full-structure mappings ran out of I/O cells (inter-chip analogue links, DAC/ADC crossings and event lines) on most chips before they ran out of op-amps: the all-analogue design on 28 chips and the hybrid on 4. Only heavily reduced structures (one compartment per branch, shared branches) fitted the I/O budget, and none of those kept the reference's behaviour.
   - *Update, 9 December 2026:* an I/O-aware partition fits both full structures (hybrid 6 chips, all-analogue 38) by spending more chips. The hybrid is the first hardware-feasible, functionally equivalent design (SIMULATED; see the update above).
   - The bitstream for the CAB configuration banks is not public. Producing a configuration therefore needs the vendor tool (AnadigmDesigner2, now distributed by Okika).
5. **AMES phase 1 closes the modelling gap, but not the hardware gap.**
   - Everything is SIMULATED against a cited AN231E04 resource model.
   - That covers: reference extraction, the multi-compartment reference model, the vendor-neutral IR, the resource model, generator, simulator, fidelity evaluator, optimiser, resource estimator, phenotype registry, GNAT analysis inside the neuron, and the first experiment.
   - Hardware compilation stops at per-chip CAM manifests plus an explicit list of steps that need the vendor tool or manual work.
   - Calibration and hardware-in-the-loop work only against simulated devices.

## 2. Physical hardware in the estate

| Item | Finding |
|---|---|
| Inventory | `swarmhpc/ansible/inventory/hosts.ini`: `[pi4] pika-host ansible_host=192.0.2.81` ("RPi4 + Okika FPAA (AARNN neuromorphic accelerator test)"); also in groups `[fpaa]` and `[aarnn_edge_devices]` ("awaiting FPAA configuration"). |
| Platform record | `inventory/group_vars/all/platform_nodes.yml`: "CrowPi2 (Raspberry Pi 4 Model B Rev 1.4) + Okika FPAA on SPI (/dev/spidev0.*)", verified 2026-10-04. |
| Ansible role | `roles/fpaa_bridge_host`: `fpaa_bridge_hat_type: okika-pika`, `fpaa_bridge_chip_type: AN231E04`, `fpaa_bridge_fpaa_count: 4`, `gpio/spi_backend: mock`, and an Okika program step that runs `program_01_synaptic_filter.py` when an `.ahf` exists (policy `software_fallback`). |
| Read-only check, 3 Dec 2026 (SSH, no writes) | Host reachable; `/dev/spidev0.0` and `/dev/spidev0.1` present; no HAT EEPROM in the device tree. This is expected, because the Pi.Ka EEPROM ships unprogrammed (PIKA-QS). `aer-fabric-bridge.service` has been failed since 2026-11-13. `/etc/aer-bridge/*.toml` has `hat_type = "okika-pika"`, `chip_type = "AN231E04"`, `fpaa_count = 4`, `gpio_backend = "mock"`, `spi_backend = "mock"`, `force_software_fallback = true`. No `.ahf` and no `fpaa/runtime_state.json` under `/opt/continuum/src/aarnn_rust/fpaa`. |
| Passive pin read (`pinctrl get`, input levels only) | GPIO23 (Pi.Ka CFGFLGb) reads high against the Pi's internal pull-down, which is consistent with the board's open-drain pull-up. GPIO24 (ACTIVATE), GPIO25 (ERRb) and GPIO26 (RESETb) read low with pull-downs. If the board is present, its chips are therefore held in reset by the floating RESETb. |
| Conclusion | A Pi.Ka (4 x AN231E04) is **probably** attached to that host, but this was **not proven**. Proof needs an active handshake: drive RESETb high, then read back ACTIVATE, ERRb and CFGFLGb. That changes hardware state, so it was not done. Nothing else in the estate (laptop USB, other inventory hosts) shows an FPAA. |
| How to reach it | `ssh <user>@192.0.2.81` (wired) or `.82` (Wi-Fi). The user is in the `spi` and `gpio` groups. The existing loader is `fpaa/okika/common/pika_loader.py` (SPI0, CE0, 32 MHz, chips chained ADDR1 = 1..4). |
| What programming needs | A primary-configuration `.ahf` per chip, made in AnadigmDesigner2 from the AMES manifests (`ames compile --backend an231e04`). Then the loader, then bridge back ends switched from `mock` to `linux`. Measuring membrane trajectories needs an external ADC or scope on the Type-1 output cells: the Pi sees each chip only through two digital lines (IO5P/IO5N). |

## 3. AN231E04 resources and limits

Sources:

- **DS21**: Okika AN231E04 datasheet rev 2.1 (2024), <https://cdn.shopify.com/s/files/1/0568/0260/7162/files/Okika_AN231E04DSv2.1.pdf>.
- **DS15**: Anadigm AN231E04 datasheet rev 1.5, <https://web.archive.org/web/20241127025247/https://www.anadigm.com/_doc/ds231000-u001.pdf>. Its tables match DS21.
- **UM**: AnadigmApex AN13x/AN23x user manual UM000231-U001d, <https://web.archive.org/web/20060502010825/http://www.anadigm.com:80/_doc/UM000231-U001.pdf>.
- **TM1-TM4**: Okika FlexAnalog training modules, <https://cdn.shopify.com/s/files/1/0568/0260/7162/files/Okika_FlexAnalog_Training_Module_N.pdf>.
- **AN302 / AN307 / AN309 / AN314 / AN317**: Anadigm application notes, via the Wayback Machine.
- **AD2**: AnadigmDesigner2 user manual UM020800-U001o.
- **HELP**: <https://help.okikadevices.com/>.
- **PIKA-QS**: Okika Pi.Ka Python programming quick start, <https://cdn.shopify.com/s/files/1/0568/0260/7162/files/Okika_PiKa_Python_Programming_Quick_Start.pdf> and <https://github.com/okikajre/pikapy>.

The same table ships in code as `An231e04::facts()` (`ames device`).

| Resource / limit | Value | Status, source |
|---|---|---|
| CABs | 4, in a 2x2 matrix; switch fabric connects any CAB to any I/O cell | VERIFIED, DS21 p3; UM s1 |
| Per CAB | 2 op-amps, 1 comparator, 8 programmable capacitor banks, 1 SAR (all fully differential switched-capacitor) | VERIFIED, UM s3.3 p9; DS21 p4 (chip: 15 op-amps including 7 in I/O cells, 4 comparators, 4 SARs, 32 capacitors) |
| Capacitor resolution | 8-bit banks; ratio matching +-0.1 %, circuit accuracy about 1 % | 8-bit and matching: SECONDARY (TM2 slides 7 and 12). Unit capacitance: UNVERIFIED |
| SAR | 8-bit, used by Multiplier and TransferFunction CAMs | VERIFIED, AN317 p1; AN314 |
| LUT | One per chip, 256 x 8 bit, shared | VERIFIED, DS21 p3; UM s4.3.1 |
| I/O cells | 7 in total: 2 Type 1 and 2 Type 1a (4 pins each), 2 Type 2 and 1 Type 2a (2 pins each); one chopper amplifier per chip | VERIFIED, UM s3.1-3.2; DS21 p3 and p20 |
| How AMES counts I/O | One analogue signal per cell (Type 2 cells in bypass); two digital lines per Type 2 cell; 7 cells per chip; one output may fan out to several chips | DERIVED. Bypass analogue on Type 2 for inter-chip links: ASSUMED |
| Clocks | ACLK 16 MHz typical, 40 MHz maximum. SYS1/SYS2 = ACLK/(1..510). Six analogue clocks = SYSx/(1..510), each with non-overlapping phases. Signals must not cross unrelated domains | VERIFIED, DS21 s1.3, s1.5.6; UM s4.2.4; TM4 slide 15 |
| CAB clock range | 1 kHz minimum (25 C; 10 kHz at 85 C) to 8 MHz maximum, depending on the CAM. Most CAMs run at 4 MHz or less | VERIFIED, DS21 s1.5.6. The 4 MHz practice figure is SECONDARY (MDPI 2024) |
| Bandwidth | DC-2 MHz typical; sample clock should be at least 10x the signal frequency | VERIFIED, DS21 p3; TM4 |
| Op-amp | Offset 3 mV typical / 18 mV maximum (250 uV / 1 mV with auto-null); noise 300 nV/rtHz; swing +-2.9 V differential; UGB 18 MHz | VERIFIED, DS21 s1.5.9 |
| Comparator | Offset 0.78 / 1.22 mV; hysteresis 0 or 10 mV; decision delay 1/2 Td + 25 ns to 3/2 Td + 25 ns | VERIFIED, DS21 s1.5.10 |
| Supply and power | 3.3 V. 0.3 mA standby; 15 mA "small" (1 GainHold + 1 I/O S&H at 1 MHz); 42 mA "nominal"; 67/75 mA "high"; 0.25 W maximum | VERIFIED, DS21 s1.5.12 |
| AMES power model | Idd = 4.6 mA + 5.2 mA per active op-amp (fit to the three operating points; clock dependence not separable) | DERIVED |
| Parameter quantisation | Every coefficient is a ratio of 8-bit capacitors, so per-clock coefficients lie in [1/255, 255]. Requested values are realised to the nearest ratio (TM4 shows a 0.6 % error) | DERIVED from VERIFIED 8-bit banks; TM4 slide 9 |
| Configuration | SPI slave (MODE=0) or self-load from SPI PROM. Primary and update configurations; shadow SRAM copied to configuration SRAM in one clock (no source says "glitch-free"). 19 banks x 32 bytes; at most 352 configuration bytes + 256 LUT bytes | VERIFIED, UM s2, s4.1, s4.3, s5; maximum payload DERIVED |
| Reconfiguration time | Full configuration under 100 us; parameter update "a few us"; auto-null adds about 60 ms | VERIFIED, AN309 p4; AN302 |
| Bitstream openness | Framing, device ID, addressing, bank map and CRC are public. The bit layout of the CAB banks (3-10) is **not** public. Okika "does not recommend users attempting to generate data files outside" its tool | VERIFIED, UM s5; Okika OTC24000 page |
| Vendor tool | AnadigmDesigner2 (offered free by Okika) produces `.ahf` files and C reconfiguration code (algorithmic and state-driven APIs) | VERIFIED, AD2 s7; HELP |
| CAM costs | GainHold = 1 op-amp. Multiplier = 1 op-amp + 1 comparator + 1 SAR (so at most 4 per chip). Arbitrary waveform = 1 op-amp + LUT + counter (at most 1 LUT-based CAM per chip) | VERIFIED, DS21 p19 note 1d/1e |
| Capacitors per CAM | Integrator 2 + inputs, multiplier 3, LUT 2, piecewise-linear 2 | ASSUMED (documented only inside AD2 help) |
| Pi.Ka (OTC2310K04-PIKA) | 4 x AN231E04, 16 MHz oscillator, SPI0 CE0 shared and chained by ADDR1; RESETb on GPIO26, CFGFLGb GPIO23, ACTIVATE GPIO24, ERRb GPIO25; IO5P/N of each chip go to Pi GPIOs; backbone switches only on channels 3 and 4; about US$156 | VERIFIED (PIKA-QS); price SECONDARY |
| Published neuron mappings | Integrate-and-fire neuron in 1 CAB at an AD2-estimated 40 mW, firing up to 174 kHz at a 4 MHz clock (Serrano-Balbontin et al., Fractal Fract 8:226, 2024). FitzHugh-Nagumo on one chip at 32 +- 28 mW, Izhikevich at 57 +- 17 mW (spiking only), Hindmarsh-Rose on 2 chips (Korkmaz et al., TJEECS 24:1729, 2016) | VERIFIED papers; power figures are tool estimates |

What this means for AARNN:

- **Real-time slow dynamics.** At the datasheet's 1 kHz minimum clock, a single 8-bit ratio realises time constants up to 255 ms, so AARNN's dendritic plateau (350 ms) and homeostasis (2 s) could not be realised by one capacitor ratio in real time. *Update, 9 December 2026:* the 1 kHz figure is a guarantee at 25 C, not a limit of the switched-capacitor law. On the Pi.Ka a FilterBilinear section followed its model on CAB clocks down to 250 Hz (tau up to 1.02 s, no measurable leak; [docs/an231/routing.md](../an231/routing.md), "Slow CAB clocks"). The plateau fits in real time on that profile. 2 s homeostasis needs about 128 Hz. A later run on 9 December held the peak ratios at 125 Hz and 62.7 Hz (tau up to 4.07 s; "Slower CAB clocks"), and `--device pika-measured` now uses 62.7 Hz as the floor. At 62.7 Hz the chain's level fell 0.68 %, which read as a leak would have made tau at Cout 1 about 17 % shorter there; timing the filter's phase the same evening measured the leak at 2 ± 2 Cout units x Hz instead, so tau at Cout 1 is within 3 ± 3 % of the model on 62.7 Hz ("The slow-clock leak, timed").
- **Multipliers and LUTs are scarce.** A chip has 4 multipliers or comparators and 1 LUT. Each NMDA gate or active-dendrite trigger realised as a LUT needs its own chip.
- **Offsets dominate the soma.** Without auto-null, the 3 mV op-amp offset, scaled by the soma integrator's input coefficient, shifts rheobase. In the AMES attribution (section 6) this was the largest single source of biological error.

## 4. Module-by-module gap (spec section 7)

The "Before" column is `origin/main`. "Phase 1" is this PR.

| AMES module | Before (file:line) | Before status | Phase 1 (this PR) | To complete |
|---|---|---|---|---|
| biological-reference | AARNN parameters exist as `config.rs` `AarnnBioParams` and `NetworkConfig` (`src/config.rs:2757`, `:3362`); the explorer reads topology (`crates/aarnn-explorer/src/model.rs:217`). No reference object, fidelity contract or provenance | missing | `biological_reference.rs`: canonical first-experiment neuron and extraction from network JSON. Uses the engine's own `AarnnBioParams`, `NetworkConfig` + `apply_aarnn_human_biomimicry_defaults`, `IzhikevichParams::from_preset` and `compute_delay_and_attenuation`. Validated, content-hashed, per-parameter provenance | Graded (non-spiking) cells, which the designed robot circuits use (typed NotYetSupported today; spiking connectomes such as C. elegans AVAL extract fine); gap junctions, STP, homeostasis and neuromodulator dynamics in the reference; multi-neuron microcircuit references |
| morphology-extractor | Engine grows arbors (`src/morphology.rs`, `growth3d`/`morpho`), but snapshots do not persist per-neuron dendrite geometry | missing | `morphology_extractor.rs`: `MorphologySource` trait; `ProceduralLayout` (labelled procedural) implemented; `SwcMorphology` and `AarnnArborSnapshot` return typed NotYetSupported | SWC import with a lambda rule; an engine exporter for grown arbors |
| electrophysiology-model | Point-neuron kernels: `src/neuron_kernels.rs:172` (Izhikevich, crate-private), `src/aarnn/dynamics.rs:183` (synaptic filter), `:513` (active dendrite) | partial (point neuron only) | `electrophysiology_model.rs`: multi-compartment AARNN neuron (soma, dendritic branches, E/I synapses with driving force, delays, adaptation, active dendrites). Bit-exact parity tests against the engine's synaptic-filter and active-dendrite functions at the native 1 ms step. Two configurations: converged (0.05 ms) reference and engine production step (1 ms) | Conductance-based soma option; STP and homeostasis; parity test for the Izhikevich transition (needs `neuron_kernels` made public) |
| circuit-ir | None | missing | `circuit_ir.rs`: vendor-neutral blocks (integrator, sum, nonlinear with implementation choice, product, comparator), analogue/digital domains, event ports with host/FPGA paths, signal scaling, clocks, constraints, calibration parameters, digital interfaces. Validated | Analogue delay primitives; plasticity state blocks; multi-neuron nets |
| fpaa-resource-model | None. `src/fpaa.rs:40` lists 7 kernel routes, not resources | missing | `fpaa_resource_model.rs`: `FpaaDevice` trait; `An231e04` with cited facts; per-block CAM costs; capacitor-ratio quantisation; clock planner over the real divider tree (2 SYS + 6 clocks); power model | Second device family (e.g. a continuous-time FPAA), measured CAM capacitor counts, temperature dependence |
| circuit-generator | None (Okika manifests list intended stages only, `fpaa/okika/*.okika.json`) | missing | `circuit_generator.rs`: genome covering compartment lumping, Rall branch sharing, receptor merging, NMDA gate realisation, driving force, partition (analogue/digital/omit), soma realisation, time scale, signal mapping, auto-null and corrections. Variants (b) and (c) are fixed genomes | Generator for networks and connectome regions; delay-line synthesis |
| circuit-simulator | Host sample tests only (`src/fpaa.rs:589`); SPICE/Xcos references (`fpaa/spice`, `fpaa/xcos`) | partial (offline references) | `circuit_simulator.rs`: ideal continuous-time mode and AN231E04 switched-capacitor mode (clocking, ratio quantisation, mismatch, offset, noise, rail clipping, clocked comparator delay, SAR/LUT quantisation, fixed point, DAC/ADC, event timing and amplitude quantisation). Each non-ideality class can be switched off for attribution | Op-amp finite gain and settling, kT/C noise (unit capacitance unknown), temperature |
| hardware-compiler | `src/fpaa.rs:354` parses `.ahf` framing; `aer_fabric_bridge/src/hardware/pika.rs:93` `configure_fpaas` is a stub | missing | `hardware_compiler.rs`: `HardwareBackend` trait with `SupportLevel`. `SimulatedBackend` (full support). `An231e04Backend`: CAM selection, CAB/chip placement, clocks, per-chip Pi.Ka manifests, plus six named manual or vendor-tool steps. `bitstream()` returns `NeedsVendorTool` | `.ahf` generation is impossible without the vendor's bank layout. Possible routes: automate AD2, or obtain the bank documentation from Okika |
| fpaa-calibration | None | missing | `fpaa_calibration.rs`: `Calibrator` trait; `SimulatedCalibrator` (offset trims from a quiet run); `HardwareCalibrator` returns NotYetSupported | Measurement path (external ADC) and per-chip calibration records in the registry |
| hardware-in-loop | Startup verification only (`src/fpaa.rs:887`) | missing | `hardware_in_loop.rs`: `HilTarget` trait; `SimulatedHil` (labelled simulated); `PikaHil` returns NeedsVendorTool / NotYetSupported with the reasons | Event driver for Type-2 inputs, ADC capture, crowpi2 bring-up |
| optimisation-engine | The explorer's beam search for neuron removal (`crates/aarnn-explorer/src/optimise.rs`) is single-cost-key | missing | `optimisation_engine.rs`: constrained NSGA-II over 5 objectives (E_bio, P_energy, A_area, L_latency, C_hardware) with no weighted collapse. Constraint modes (hardware-only, biological, functional). Archive. `Surrogate` hook (`NoSurrogate`). Deterministic. Checkpointed every generation with bit-exact floats. Resumes to an identical front. Cancellable | Surrogate/Bayesian model; island parallelism; distributed evaluation |
| gnat-analysis | `crates/aarnn-explorer/src/gnat.rs:518` (`analyse`), `:646` (`calibrate`), `:611` (`participation`): network level | partial (network level) | `gnat_analysis.rs`: the explorer's GNAT code applied inside the neuron. Nodes: afferents, compartments, soma. Calibrated threshold. Candidates (lumping, branch sharing, minimum tier) are verified by AMES with separate verdicts and priced on the device | Network-level reductions from explorer runs priced on FPAA; feed verified tiers back into the explorer library |
| fidelity-evaluator | The explorer's task suites (`tasks.rs`, `stats.rs`) are network-function only | missing | `fidelity_evaluator.rs`: coincidence factor, van Rossum distance, spike-count error, soma and dendrite RMSE, adaptation index, F-I curve, dendritic integration (synchronous and asynchronous), perturbation response. Separate biological and functional verdicts with explicit thresholds. Held-out split only for verdicts | Thresholds normalised to intrinsic reliability once noisy references or recordings exist |
| resource-estimator | `crates/aarnn-explorer/src/pipeline.rs:981` lists "energy, silicon area, FPAA/ASIC placement" as `not_available` | missing | `resource_estimator.rs`: chip partitioning with I/O accounting, power, energy per biological second, timing, cost, instances per chip, time-multiplexing analysis (section 5 below), extrapolation | Interconnect and board-level models; measured power |
| distributed-scheduler | The explorer has Slurm dispatch (`crates/aarnn-explorer/src/slurm.rs`) | partial (explorer only) | `distributed_scheduler.rs`: `LocalScheduler` (bounded, ordered, cancellable); `RemoteScheduler` trait; `SlurmScheduler` returns NotYetSupported | `ames worker` entry point plus reuse of the explorer's Slurm scripts or Conductor work items |
| phenotype-registry | `crates/aarnn-explorer/src/library.rs` (explorer library) | missing for circuits | `phenotype_registry.rs`: versioned, content-addressed, immutable records with reference, circuit, hardware revision, operating conditions, calibration, resources, both verdicts, suite hashes and provenance; lock file; index rebuild; tamper detection | Signing; a shared store; registry-backed reuse in network synthesis |

Engine-side FPAA material outside section 7 is unchanged by this PR:

- `src/main.rs:807` (`--fpaa-*` flags)
- `src/ui.rs:7838` (FPAA Offload panel)
- `src/config.rs:100` (`FpaaConfig`)
- the FPAA notes in `src/aarnn/{dynamics,plasticity,transmission}.rs`

They remain the runtime route-selection surface. AMES does not touch `Runner`.

## 5. Time multiplexing and capacity method

| Category | AN231E04 reality | AMES phase 1 |
|---|---|---|
| Dedicated continuous | Straightforward: one configuration permanently represents a structure | Every first-experiment variant runs in this category |
| Reconfigurable persistent | Parameter updates through shadow SRAM take a few us (AN309), but **state retention across an update is undocumented** (UNVERIFIED). Auto-null adds about 60 ms | `multiplex_analysis` reports the overhead and flags retention as unverified |
| Time-multiplexed | The device has no integrator read-out or preload. State must leave and re-enter through I/O cells and external converters. Full reconfiguration takes under 100 us | `multiplex_analysis`: hardware time per structure = time_scale + swaps x (reconfiguration + capture + restore), with capture/restore parallelised over the available analogue I/O. It pays off only for accelerated circuits that tolerate one slice of interaction latency |

Capacity is never "advertised CABs". AMES reports, per fidelity class:

- how many reference compartments and neurons one AN231E04 represents (`instances_per_chip` for single-chip circuits, otherwise 1/chips per neuron);
- energy per biological second (`P x time_scale` plus FPGA terms);
- timing accuracy (held-out spike-time error plus comparator and event resolution).

It counts only implementations that passed the held-out verdict of that class. `extrapolate()` scales the measured capacity to N structures and attaches caveats; it never uses a fixed device count.

## 6. What the first experiment adds to the gap picture (SIMULATED)

See [first-experiment.md](first-experiment.md) for numbers. In short:

- The full all-analogue structure realised as an **ideal** circuit reproduces the reference, so the IR, generator and simulator are faithful.
- The switched-capacitor device model loses fidelity mainly through 8-bit coefficient, SAR and LUT quantisation. Without auto-null, op-amp offsets also break input/output equivalence. Real-time clocking alone costs about one tolerance on spike timing.
- The all-analogue (28 chips) and hybrid (4 chips plus FPGA) mappings keep input/output behaviour on the main simulated device, but not on every instance. They miss biological fidelity by 1.2-1.5x tolerance (spike timing, adaptation, perturbation response) and exceed the I/O cells on most chips.
- No search found a hardware-feasible circuit that met either acceptance constraint, even with a 64-chip budget. The verified biologically faithful capacity of one AN231E04 for this neuron is zero (simulated).
- GNAT simplification proposals inside the neuron (lumping the apical branches; the minimum tier) failed verification on held-out stimuli.

## 7. Concrete follow-ups (beyond this PR)

1. **crowpi2 bring-up.**
   - Confirm the Pi.Ka with an active handshake (RESETb high, then read ACTIVATE, ERRb and CFGFLGb).
   - Switch the bridge back ends from `mock` to `linux` and fix the failed service.
   - Program the vendor sample (`4osc.ahf`), then one AMES chip manifest built in AnadigmDesigner2.
2. **Measurement path.** Add an external ADC on the Type-1 output cells and an event driver for the Type-2 inputs with sub-10 us timing. Then implement `PikaHil` and `HardwareCalibrator`.
3. **Replace ASSUMED figures.**
   - CAM capacitor counts, from AD2's resource panel per CAM.
   - Unit capacitance.
   - Power versus clock, by measuring Idd at several clocks.
   - FPGA energy.
4. **Measure state retention during update configurations.** This decides whether the reconfigurable-persistent category works.
5. **Make `neuron_kernels::izh_transition` public**, or add a public wrapper, so the reference can share the engine's exact soma transition rather than mirror it.
6. **Extend the reference and generator to microcircuits.** Price explorer-verified network reductions on the FPAA and register them as phenotypes.
7. **Add a surrogate model** (for example a Gaussian process on E_bio) behind the `Surrogate` hook, and remote evaluation through the explorer's Slurm path.
8. **Add a second device family** (a continuous-time FPAA) behind `FpaaDevice`, to test whether AARNN's slow dynamics fit better without switched-capacitor clocks.
