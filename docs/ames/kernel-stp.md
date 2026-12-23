# Short-term plasticity kernel on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_stp.rs`, which reuses the synaptic-filter simulator. Three inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`); `FilterBilinear` low-pass sections on their own down to a 62.7 Hz CAB clock (tau up to 4.07 s, 9 Dec 2026); and the integrator leak bound (2 ± 2 Cout units × Hz). The converters and phase-locked host writes are ASSUMED. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

Can the AN231E04 hold the engine's short-term plasticity (`FpaaKernel::ShortTermPlasticity`, Tsodyks–Markram) closely enough to pass the functional and biological verdicts on held-out spike trains? The design questions are:

- which of the two states go on the chip, and what the host computes;
- which converters are needed;
- which clocks;
- how far the depression-only reduction departs from the engine;
- where the GA's time-constant range stops being realisable.

## The kernel

The Runner keeps two states per presynaptic site, the utilisation `u` and the available resources `x`, starting at `u = U`, `x = 1` (`src/runner.rs:7258-7265`). Each step, `aarnn::plasticity::stp_step` (`src/aarnn/plasticity.rs:304`) runs:

```text
decay   u <- u d_f + U (1 - d_f)        x <- x d_r + (1 - d_r)
spike   rel = clamp(u x, 0, 1)
        x  <- max(x - rel, 0)           u <- clamp(u + U (1 - u), 0, 1)
```

The Runner divides each release by U before transmission (`src/runner.rs:13466-13470`, `stp_baseline_*` at 22695-22715): the stored weight is the synapse's resting efficacy, so a spike after silence transmits the weight, and STP adds facilitation and depression around it. The harness compares that normalised release, `rel / U`.

| Item | Where |
|---|---|
| step | `aarnn::plasticity::stp_step`, `src/aarnn/plasticity.rs:304` |
| release phase | `Runner::apply_cpu_stp_release_phase`, `src/runner.rs:11903` |
| decays | `aarnn::dynamics::precalculate_decays` (`src/aarnn/dynamics.rs:149`), `d = exp(-dt / tau)` |
| defaults | `src/config.rs:516-519`: U 0.2, `tau_rec` 800 ms, `tau_facil` 200 ms |
| GA ranges | `src/ga.rs:5272-5274` (and the mutation at 5801-5809): U 0-1, `tau_rec` 10-5000 ms, `tau_facil` 10-2000 ms |

Between spikes both states relax to rest as first-order leaky integrators, so a `FilterBilinear` section holds either one as it holds a synaptic branch (see [kernel-synaptic-filter.md](kernel-synaptic-filter.md)). At a spike the jumps depend on the states themselves (`-u x` out of x, `+U (1 - u)` into u). Those are one multiply each, and the host computes them.

The reference is `stp_step` itself, called from the Runner's initial state; the tests check the harness against it step by step.

## Circuits

Each section is a first-order `FilterBilinear` low-pass, fed by host writes, as in the synaptic filter. The same rules carry over:

- per-step clocks, or one tick every K steps;
- the pole limit (`tau x ticks per step <= ~256`);
- the measured leak;
- external converters.

| Class | On the chip | On the host | Readouts |
|---|---|---|---|
| host-jump | a u section and an x section | decays both reads one step, computes `rel = u x` at a spike, writes the jumps (`rel` out of x, `U (1 - u)` into u) | two |
| host-jump/dc | as host-jump, but the sections hold u and x themselves | as host-jump, plus a DC baseline deposit into each section every step (`(1 - d_f) U` and `1 - d_r`) | two |
| split/x-on-chip | the x section | u exactly (one multiply-add per step and the jump), `rel`, the x deposit | one |
| split/u-on-chip | the u section | x digitally, `rel`, the u jump | one |
| depression-only | an x section | `rel = U x` (U constant): the reduced kernel | one |

Two notes on the host's part:

- **Deficit coordinates.** Except in the `dc` classes, the sections hold `1 - x` and `u - U`. These rest at zero, so the sections take deposits only at spikes (`rel` and `U (1 - u)`), and a gain error in a section scales only the departure from rest, not the resting state.
- **Decimated sections.** A section ticking once every K steps takes one write per block: the decay-weighted sum of the block's deposits (`acc <- d acc + deposit`, exact for the engine's per-step order). A bilinear section shows half of each write at the tick that takes it and half at the next tick. Its reading is the mean of the state before and after the block. The host therefore adds half the block's change, `0.5 (X - (1 - d^K) x_prev)`, to its read. Between ticks it predicts the state from that completed read and the deposits written since (`d^since x + pending`). The `/no-predict` ablation uses the raw read.

The host's order matches the engine's: it reads each section at the end of a step, and at the next step it decays the reads one step, computes the release and writes the jumps. A write reaches its section at the section's next tick: half a step later, or half a step after the end of its block.

Class names add the converters as `<DAC>-<ADC>-bit` (one number when both are the same), `/synced` when the host writes are phase-locked to the CAB clocks (ASSUMED), `/free` when they are not, and `/no-predict`.

## Method

The method follows the synaptic filter's, the active dendrite's and the adaptive threshold's.

- **Suites.** The training and held-out suites use disjoint seed namespaces and different rates, intervals and delays; the tests check that both are deterministic. Each episode starts after a silence of five times the longer time constant (at least 1 s, at most 20 s), so every suite fits in 200 000 steps up to the GA's corner (2000 ms, 5000 ms).
  - **Training:** isolated spikes (6); regular trains at 3, 15 and 40 Hz; pairs at 15, 30, 70, 150, 300 and 700 ms; recovery probes after 8 spikes at 30 Hz, at 0.09 to 2.8 times `tau_rec`; Poisson at 8 Hz (15 s); 80-150 Hz bursts of 15-50 ms on a 1 Hz background.
  - **Held-out:** isolated spikes (8); regular trains at 2, 5, 10, 20 and 50 Hz; pairs at 10, 20, 50, 100, 200, 500 ms and 1 s; recovery probes after 10 spikes at 20 Hz, at 1/16 to 2 times `tau_rec` (50 ms to 1.6 s at the default); Poisson at 5 and 20 Hz; 100-200 Hz bursts of 20-80 ms.

  A regular train runs for five times the longer time constant (10 to 300 spikes), long enough to reach its steady state.
- **Device.** Each design is simulated clock by clock, with:
  - capacitor-ratio mismatch (0.1 %, 1 sigma);
  - auto-nulled op-amp offsets;
  - noise;
  - the measured integrator leak, drawn per section;
  - host write latency (measured) and jitter (20 µs, ASSUMED);
  - converter quantisation;
  - clipping at the rails.
- **Tuning.** Coordinate descent on the training suite only, over:
  - each section's clock (the synaptic filter's lattice: one tick every 15, 12, 8, 6, 4, 3 or 2 steps, or 1 to 64 ticks per step);
  - the headroom (1.2 to 6 times the training range; a decimated section's input range is the largest decay-weighted block sum on the training suite).

  The score is the worst metric-to-threshold ratio over 8 device instances drawn from the training seed namespace. A design with a hardware-rule violation scores worse than any realisable one, and a design that fails the functional verdict ranks after every one that passes (`FUNCTIONAL_FAIL_RANK`). The depression-only classes are tuned against the reduced kernel they realise.
- **Verdicts.** Held-out, over 8 other device instances. A design with a violation passes nothing. All thresholds are PROPOSED.
  - **Functional:** the per-spike release over U, RMS error over the engine's per-spike range on each stimulus (floored at 0.1), worst stimulus, at most 5 %.
  - **Biological:**

    | Check | Measure | Threshold |
    |---|---|---|
    | Paired-pulse ratio | second release over first, at each interval, relative | 5 % |
    | Steady state | mean release over the last 30 % of each regular train, relative | 5 % |
    | Recovery tau | `rest - rel(delay) = A exp(-delay / tau)` fitted to the probe releases (least squares, A in closed form), each system against its own fit | 5 % |
    | Facilitation tau | the decay of u after an isolated spike, against the same system's trace with the spikes removed (the adaptive threshold's kernel baseline) | 5 % |
    | First release | each spike after a silence of four time constants or more, relative | 5 % |

  - **The reduced kernel.** The depression-only designs are also scored against the reduced kernel. The digital reduced kernel is scored against the engine on the held-out suite, which separates the reduction's departure from the hardware's.

## Findings

All findings are SIMULATED unless marked otherwise.

### 1. With deficit coordinates, synced writes and the host's completion, every full-kernel class passes, at 12 bits too

At the default time constants, every synced full-kernel class in deficit coordinates with the host's completion (all but `/no-predict`) passes 8/8 functional and 8/8 biological. That includes 12-bit converters (worst ratio 0.26) and the mixed 16-12 and 12-16 pairs.

| Design | Clocks u / x (Hz) | Functional | Biological | Worst ratio | Release NRMSE max | Per chip |
|---|---|---|---|---|---|---|
| split/u-on-chip/16-bit/synced | 250 / - | 8/8 | 8/8 | 0.06 | 0.25 % | 3 |
| split/u-on-chip/12-bit/synced | 125 / - | 8/8 | 8/8 | 0.10 | 0.50 % | 3 |
| host-jump/12-16-bit/synced | 125 / 66.7 | 8/8 | 8/8 | 0.18 | 0.92 % | 1 |
| host-jump/16-bit/synced | 125 / 66.7 | 8/8 | 8/8 | 0.19 | 0.95 % | 1 |
| split/x-on-chip/16-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.23 | 1.14 % | 3 |
| host-jump/12-bit/synced | 83.3 / 66.7 | 8/8 | 8/8 | 0.26 | 1.32 % | 1 |
| split/x-on-chip/12-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.26 | 1.31 % | 3 |

- **The worst stimulus is the 2 Hz train** for every x-on-chip design: its per-spike range is small (0.14 of the resting release), so a small error in the recovered x weighs most there.
- **Split designs pack three per chip.** One section uses two of the seven analogue I/O cells. host-jump uses four, so one fits.
- **u-on-chip is the most accurate.** The x state, whose time constant is the long one and whose jumps are the large ones, is exact on the host. What is left is the facilitation section's error, which the release sees scaled by x.

### 2. The sections must hold the deficits, not the states

The `dc` classes hold x and u themselves, with a DC baseline deposit every step. They pass biological 8/8 but fail the functional verdict on some instances:

| Design | Default: functional | Release NRMSE max | 200/3500 ms: functional | Release NRMSE max |
|---|---|---|---|---|
| host-jump/dc/16-bit/synced | 7/8 | 5.98 % | 3/8 | 14.77 % |
| host-jump/dc/12-bit/synced | 5/8 | 7.74 % | 0/8 | 14.68 % |
| host-jump/16-bit/synced (deficits) | 8/8 | 0.95 % | 8/8 | 1.31 % |

At rest x = 1 fills most of the section's range, so every error that scales the state shows in the resting release. That includes the per-section leak draw (2 ± 2 Cout units × Hz). That leak changes the section's DC gain `Cin / (Cout + leak / f)` by up to ±0.75 % at the default (Cout 4 at 66.7 Hz), and by up to ±3 % at 3.5 s (Cout 1).

- **Where it shows.** The worst stimuli are the isolated spikes and the 2 Hz train. There the engine's per-spike range is near zero, so the functional metric floors at 0.1: a 0.6 % resting error reads as 6 % NRMSE.
- **Deficit coordinates avoid it.** `1 - x` and `u - U` rest at zero, take deposits only at spikes, and a gain error scales only the departure from rest.

### 3. The 800 ms recovery needs a decimated section, and the host must complete its writes

- **Decimation.** At one tick per step, the 800 ms pole needs `Cint / Cout` of about 800. One tick every 2 or 3 steps still needs more than 255 with the leak. One tick every 4 steps or slower holds it. The test `the_800_ms_recovery_is_realisable_only_when_decimated` checks the whole lattice. The tuner chose one tick every 15 steps (66.7 Hz) for every synced x section except the `/no-predict` one.
- **Completion.** A bilinear section shows half of each write at the tick that takes it and half at the next tick. For a section ticking every 15 steps, half of a spike's deposit is missing from the read for up to 15 steps, and the next release is computed from it. The host knows what it wrote, so it adds half the block's change, `0.5 (X - (1 - d^K) x_prev)`. That is exact for an ideal device: the reading is the mean of the state before and after the block.
- **Without the completion and between-tick prediction** (`/no-predict`), host-jump/16-bit fails functional 0/8 at both time-constant sets. The release NRMSE is 10.95 % on the 100-200 Hz bursts at the default, where the tuner moved x to one tick every 4 steps to cut the lag, and 23.52 % at 3.5 s. Biological still passes 8/8 at the default: with a tick every 4 steps, the missing half has arrived before the second spike of even the 10 ms pair, and the steady states average over the lag. At 3.5 s the x section ticks every 15 steps, and it fails 0/8 (paired-pulse ratio 11.13 %).

### 4. Host writes must be phase-locked to the CAB clocks (ASSUMED)

`host-jump/16-bit/free` carries two violations at both time-constant sets.

- **One tick per step is too slow.** At one tick per step the 1 ms clock period is not shorter than the 0.88 ms a host input is surely held, so an input can fall between ticks.
- **Faster is out of reach.** At two ticks per step or faster, the 200 ms pole already needs `Cint / Cout` of about 400.
- **Decimation needs the lock.** A decimated section needs block-summed writes locked to its tick.

This is the same phase-locked host tick that the synaptic filter's slow NMDA branch, the active dendrite's slow calcium and the adaptive threshold's rate section need.

### 5. Depression-only is not a valid reduction at the default U

The depression-only designs realise their own kernel: 8/8 and 8/8 against the reduced kernel at the default time constants (worst ratio 0.15 at 16 bits). But the reduced kernel itself departs from the engine before any hardware:

| Held-out measure | Engine | Reduced kernel (U constant) | Departure |
|---|---|---|---|
| paired-pulse ratio at 10 ms | 1.41 (facilitates) | 0.80 (depresses) | 43.2 % |
| steady-state release / U at 5 Hz | 0.709 | 0.587 | 19.4 % (worst rate) |
| fitted recovery tau | 928 ms | 794 ms | 14.5 % |
| release NRMSE (worst stimulus) | | | 62.6 % |
| facilitation | u kernel, tau 200 ms | none | - |

At U = 0.2 the jump `U (1 - u)` lifts u from 0.2 to 0.36 at the first spike, so short-interval pairs facilitate (1.41 at 10 ms) where the reduced kernel can only depress (0.80). The reduction is closer at 3.5 s, but the paired-pulse departure stays at 43.2 %, and the release NRMSE at 51.9 %. Dropping facilitation saves one section (or one multiply-add on the host). It does not keep the kernel's function, so it should not be used where the engine runs STP at this U. Whether it holds at larger U, where `U (1 - u)` is smaller, is open.

### 6. A 12-bit DAC loses the deepest depression at large headroom

At 200/3500 ms, the 50 Hz train settles at a release of 2.8 % of the resting release (0.0057 per spike). In an x section ticking every 15 steps, that is a block deposit of about 0.004. Two classes fail biological for this reason:

- **host-jump/12-16-bit/synced, 0/8.** The tuner chose headroom 6, so its 12-bit DAC full scale is 5.77 and the LSB 2.8e-3. The 50 Hz steady state is then off by 11.58 %.
- **depression-only/12-bit/synced, 1/8 against its own kernel.** The same headroom gives 17.44 %.

The 12-bit designs with headroom 1.2-1.5 pass, and so does every 16-bit design. The training suite's fastest regular train is 40 Hz, so the tuner did not see the deepest held-out depression.

### 7. Near the floor, the x section's leak shows in the recovery

At 3.5 s the x section runs at the 66.7 Hz floor with Cint 240 and Cout 1, so the leak draw (±0.03 Cout units a tick) is ±3 % of Cout.

- **Designs with x on the chip** pass, with recovery-tau errors of 2.76-2.86 % and steady-state errors of 2.83-3.39 % (worst ratios 0.57-0.68).
- **split/u-on-chip** does not have the section and stays at 0.06 (16-bit) and 0.16 (12-bit).

## Results

| Design | Default: clocks u / x (Hz) | Functional | Biological | Worst ratio | 200/3500 ms: clocks u / x (Hz) | Functional | Biological | Worst ratio | Per chip |
|---|---|---|---|---|---|---|---|---|---|
| host-jump/16-bit/synced | 125 / 66.7 | 8/8 | 8/8 | 0.19 | 83.3 / 66.7 | 8/8 | 8/8 | 0.57 | 1 |
| host-jump/12-bit/synced | 83.3 / 66.7 | 8/8 | 8/8 | 0.26 | 1000 / 66.7 | 8/8 | 8/8 | 0.67 | 1 |
| host-jump/16-12-bit/synced | 83.3 / 66.7 | 8/8 | 8/8 | 0.25 | 166.7 / 66.7 | 8/8 | 8/8 | 0.58 | 1 |
| host-jump/12-16-bit/synced | 125 / 66.7 | 8/8 | 8/8 | 0.18 | 250 / 66.7 | 8/8 | 0/8 | 2.32 | 1 |
| host-jump/dc/16-bit/synced | 250 / 66.7 | 7/8 | 8/8 | 1.20 | 250 / 66.7 | 3/8 | 8/8 | 2.95 | 1 |
| host-jump/dc/12-bit/synced | 125 / 66.7 | 5/8 | 8/8 | 1.55 | 83.3 / 66.7 | 0/8 | 0/8 | 2.94 | 1 |
| host-jump/16-bit/synced/no-predict | 250 / 250 | 0/8 | 8/8 | 2.19 | 83.3 / 66.7 | 0/8 | 0/8 | 4.70 | 1 |
| host-jump/16-bit/free | 2000 / 2000 | 0/8 | 0/8 | n/a (2 violations) | 2000 / 2000 | 0/8 | 0/8 | n/a (2 violations) | 1 |
| split/x-on-chip/16-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.23 | - / 66.7 | 8/8 | 8/8 | 0.59 | 3 |
| split/x-on-chip/12-bit/synced | - / 66.7 | 8/8 | 8/8 | 0.26 | - / 66.7 | 8/8 | 8/8 | 0.68 | 3 |
| **split/u-on-chip/16-bit/synced** | 250 / - | **8/8** | **8/8** | **0.06** | 83.3 / - | **8/8** | **8/8** | **0.06** | 3 |
| **split/u-on-chip/12-bit/synced** | 125 / - | **8/8** | **8/8** | **0.10** | 66.7 / - | **8/8** | **8/8** | **0.16** | 3 |
| depression-only/16-bit/synced | - / 66.7 | 0/8 | 0/8 | inf (no facilitation) | - / 66.7 | 0/8 | 0/8 | inf | 3 |
| depression-only/12-bit/synced | - / 66.7 | 0/8 | 0/8 | inf (no facilitation) | - / 66.7 | 0/8 | 0/8 | inf | 3 |

Against the reduced kernel they realise, the depression-only designs pass 8/8 and 8/8 at the default (worst ratios 0.15 and 0.18). At 200/3500 ms they pass 8/8 and 8/8 at 16 bits (0.60), and 8/8 and 1/8 at 12 bits (finding 6).

The full tables are in [results/stp-2026-12-09/summary.md](results/stp-2026-12-09/summary.md) and, for the slow case, [summary-tau-200-3500.md](results/stp-2026-12-09/summary-tau-200-3500.md). They include every metric, the codes, violations, parts, the engine's steady-state and paired-pulse curves, and the reduced kernel's.

## Recommended circuit (SIMULATED)

**`split/u-on-chip/12-bit/synced`.** One facilitation section on the chip, holding `u - U`, a 12-bit input DAC and a 12-bit ADC (both ASSUMED external parts), with host writes phase-locked to the CAB clock (ASSUMED).

Each step, the host:

- decays its x one step (one multiply-add);
- decays its read of the u section one step;
- at a spike, computes `rel = u x`, takes it out of x, and adds `U (1 - u)` to the u section's block sum;
- writes the block's decay-weighted sum once per tick;
- reads the section, adding the half-written block and the deposits since its last tick;
- transmits `rel / U`.

Why this one:

- **Both time-constant sets.** It passes 8/8 and 8/8 at the default (worst ratio 0.10) and at 200/3500 ms (0.16). The 16-bit version reaches 0.06 at both.
- **Density.** It packs three per chip (two of the seven analogue I/O cells each; one op-amp each).
- **The whole GA range.** The recovery tau, which the GA samples up to 5 s (`src/ga.rs:5273`), stays on the host, so the 3.84 s section limit (see Limits) never applies. The facilitation tau reaches 2 s in the GA, within one section's reach at one tick every 8 or more steps.
- **Cheap converters.** 12 bits suffice. The u section's deposits are the jumps `U (1 - u)` (0.16 at the first spike), which are far above a 12-bit LSB.

| Time constants | Section | f_clk | SYS/CAB divider | Steps per tick | Cin | Cint | Cout | tau realised | Headroom | DAC full scale | State full scale | R_in | R_f | C_f |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 200 ms, 800 ms (default) | u | 125 Hz | 256/500 | 8 | 129 | 221 | 9 | 200.1 ms | 1.2 | 0.451 | 0.802 | 62 MΩ | 889 MΩ | 221 pF |
| 200 ms, 3500 ms | u | 66.7 Hz | 480/500 | 15 | 164 | 193 | 15 | 200.1 ms | 1.5 | 0.791 | 1.003 | 91.5 MΩ | 1 GΩ | 193 pF |

- **Full scales.** The DAC's full scale is the largest decay-weighted block sum of the jumps on the training suite times the headroom. The section's range is the largest `u - U` on the training suite times the same headroom.
- **Continuous-time equivalent.** An inverting lossy integrator with tau = R_f·C_f, using an ASSUMED 1 pF unit capacitor. On a PCB, scale the impedances.
- **Clocks.** The tuner chose different clocks for the same 200 ms tau because the training suites differ. Both are on the decoded divider lattice.

The alternatives, by what they keep on the chip:

- **Both states on the chip.** `host-jump/12-bit/synced` (worst ratio 0.26 at the default, 0.67 at 200/3500 ms). The u section runs at 83.3 Hz (384/500, Cin 166, Cint 243, Cout 15), and the x section at 66.7 Hz (480/500, Cin 209, Cint 213, Cout 4, tau 800.3 ms). One fits per chip, and the recovery tau is limited to about 3.84 s.
- **Recovery on the chip.** `split/x-on-chip/12-bit/synced` (0.26 and 0.68), three per chip, with the same x section. It is limited to recovery taus of about 3.84 s, and the leak shows near that limit (finding 7).

## Limits

- **A time constant above about 3.84 s cannot be built in one section at real time.**
  - Phase-locked writes need a whole number of steps per tick.
  - With the 16 MHz ACLK and two dividers of at most 510, the slowest such clock is 66.7 Hz, one tick every 15 steps. Sixteen steps would need 62.5 Hz, which the dividers cannot make. The measured floor is 62.7 Hz.
  - The codes reach a per-tick leak of about 1/256, so tau ≤ about 256 × 15 ms = 3.84 s.
  - The GA samples the recovery tau up to 5 s (`src/ga.rs:5273`). Above 3.84 s, x must stay on the host: that is the recommended split, which has no limit there. The facilitation tau range (up to 2 s) is reachable.
  - As for the adaptive threshold, a slower ACLK (ASSUMED, not measured) or a host-assisted pole could reach further. A slower engine step changes the biological cadence, so it is not proposed without the user's agreement.
- **Near the limit, the leak bound shows.** At 3.5 s the x section has Cout 1, and the leak draw moves its tau by up to about 3 % (finding 7).
- **Converters and phase-locked writes are ASSUMED.** The Pi.Ka has no ADC path, and the phase-locked host tick is not built.
- **U.** The GA samples U from 0 to 1. The Runner divides the release by U clamped to at least 1e-3, and the harness refuses U below 1e-3. Only U = 0.2 was run.

## Metrics are PROPOSED

The thresholds (5 % each) are proposals, chosen to match the other kernels. Three properties of the proposal:

- **The functional floor.** The NRMSE floors the engine's per-spike range at 0.1 of the resting release. On stimuli where every spike sees a rested synapse (the isolated spikes), the functional threshold is then 0.5 % of the resting release, ten times stricter than the 5 % first-release check. This is what fails the `dc` classes (finding 2).
- **The recovery tau is a mixture.** It is a single exponential fitted to probe releases, so it mixes recovery with the decay of facilitation: the engine fits 928 ms for `tau_rec` 800 ms and 3688 ms for 3500 ms. Each system is compared against its own fit, as the adaptive threshold compares kernel taus.
- **The facilitation tau is read from u.** It is the decay of u after an isolated spike (the host's view of u for a design), measured against the same system with the spikes removed. A design without facilitation has no such tau and fails the check outright.

## Open items

- **Hardware validation.** This needs a 12- or 16-bit DAC and ADC on the Pi.Ka, and the phase-locked host tick shared with the other slow kernels.
- **GA corners.** Only the default and one slow point were run. Not run: `tau_facil` 10 ms or 2000 ms, `tau_rec` 10 ms or 5000 ms, and U near 0 or 1.
- **Depression-only at larger U.** The facilitation jump `U (1 - u)` shrinks as U grows, so the reduction may hold at large U. A U sweep against the engine (`--u`) would say where.
- **The training suite's fastest regular train is 40 Hz.** A 60 Hz train in the training suite might stop the tuner choosing headroom 6 for 12-bit DACs (finding 6). This changes the suite, so it is proposed, not made.
- **The Runner's provisional release.** The Runner computes a frame's exact release in the next step's STP phase, and consults a provisional `clamp(u x) / U` in between (`stp_release_s_at`, `stp_release_h_at` and `stp_provisional`, `src/runner.rs:22652-22692`). The harness compares the per-spike release only.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel stp --out D [--tau-ms FACIL,REC] [--u U]
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8).
- **Time constants.** `--tau-ms 200,3500` reproduces the slow case. Both values must be in (0, 10000] ms.
- **Run time.** About 25 s at the default time constants and about a minute at 200/3500 ms.
- **Output.** It writes `D/report.json` and `D/summary.md`.
- **Build note.** Adding this module repartitioned the crate's codegen units, and rustc 1.92 (LLVM 21) then segfaulted in its loop vectoriser (`VPIRPhi::execute`). The crash was in a max reduction in `kernel_active_dendrite::evaluate`, whose bounds-check exit kept the loop index live. That loop now iterates over zipped slices. It gives the same values, and the active-dendrite tests pass unchanged.
