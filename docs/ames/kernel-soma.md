# Soma membrane on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_soma.rs`, which reuses the synaptic-filter and NMDA-gate internals. Three inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`); `FilterBilinear` low-pass sections down to a 62.7 Hz CAB clock (9 Dec 2026); and the integrator leak bound (2 ± 2 Cout units × Hz). The TransferFunction (LUT) CAM, the rectifiers, the comparator reset, the converters and phase-locked host writes are ASSUMED. Everything marked ASSUMED is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

The soma turns the summed input into spikes. Its spike timing, its firing rate against input (F-I), its adaptation, its threshold and how it responds to brief and oscillating inputs are what the rest of the network sees of a neuron. This harness asks three questions.

- **Engine form.** Can the AN231E04 carry the engine's Izhikevich soma, with the engine's adaptive threshold, closely enough to pass the functional and biological verdicts on held-out inputs? Which way of making the quadratic term works: the chip's lookup table, a split table with rectifiers, or piecewise-linear tangents? Should the reset happen on the chip or be written by the host? What does each design cost per chip?
- **Biology.** How far is the engine's soma from a conductance-based neuron of the same class (Pospischil et al. 2008), measured on spike timing, spike width, F-I, adaptation, the phase-response curve, subthreshold resonance and rebound?
- **Conductance-based form on chips.** Can a set of AN231E04s carry the conductance-based model itself, and how many chips does one neuron need?

The engine is not changed here. Departures from biology are reported for the user to decide on.

## The kernel

`neuron_kernels::izh_transition` (`src/neuron_kernels.rs:172`) applies one step of the Izhikevich model with the engine's adaptive threshold:

```text
used   = clamp(thr, thr_min, thr_max)                  threshold offset, subtracted from the input
dv/dt  = 0.04 v^2 + 5 v + 140 - u + I - used
du/dt  = a (b v - u)
v >= 30 mV  ->  v = c,  u = u + d,  thr = clamp(thr + increment)
```

| Item | Where |
|---|---|
| step | `neuron_kernels::izh_transition`, `src/neuron_kernels.rs:172` |
| integration | `neuron_kernels::integrate`, `src/neuron_kernels.rs:127`: forward Euler in ceil(dt / 0.5 ms) sub-steps, u from the new v, stopping at the crossing |
| presets | `IzhikevichParams::from_preset`, `src/config.rs:324`: RS (0.02, 0.2, -65, 8), IB (0.02, 0.2, -55, 4), FS (0.1, 0.2, -65, 2), CH, LTS |
| default preset | `AarnnBioParams::izh_preset = "RS"` (`src/config.rs:531`) |
| refractoriness | absolute, round(2 ms / dt) steps; a crossing during it still resets v but is not a spike |
| threshold offset | decays with tau 200 ms, +0.5 per spike, clamped to [-2, 5], with rate homeostasis toward 3 Hz (tau 2000 ms, gain 0.25), as in [kernel-adaptive-threshold.md](kernel-adaptive-threshold.md) |

The harness's engine reference reuses the adaptive-threshold harness's transcription of the Runner's decay, transition and record phases (`kernel_adaptive_threshold.rs`), and a test checks it against `Runner` neurons step by step. The engine runs at dt = 1 ms, so a step has two 0.5 ms Euler sub-steps.

## The biology

Two references sit beside the engine.

- **The same model, converged.** Forward Euler at 0.005 ms with refractoriness in milliseconds, the threshold offset and the rate estimate decaying continuously, and spikes at their true times. Halving the step moves spike times by at most about 0.1 ms over 600 ms (test `converged_reference_is_converged`). This is what the engine's equations mean; the gap between it and the engine is the engine's integration error at 1 ms.
- **A conductance-based neuron of the same class.** Pospischil et al. (2008, Biol. Cybern. 99:427) fitted single-compartment Hodgkin–Huxley models with an M-current to cortical regular-spiking and fast-spiking cells: Na+ and K+ (delayed rectifier) currents with Traub–Miles kinetics, a slow M-type K+ current for adaptation, and a leak. RS: gL 0.1, EL -70, gNa 50, ENa 50, gKd 5, EK -90, gM 0.07 mS/cm², tau_max 1000 ms, VT -56.2 mV, C 1 µF/cm². FS: gL 0.15, gKd 10, no M-current, VT -63 mV. IB has no match here: the paper's IB model adds an L-type Ca2+ current, which is not modelled. It is integrated with RK4 at 0.01 ms; a spike is an upward crossing of -20 mV.

Both are compared on the same protocol, in each model's own rheobase units: rheobase by bisection on 1 s steps; F-I at 1.1, 1.5, 2, 3 and 4 times rheobase; initial rate, adaptation and burst fraction at 2x; first-spike latency; spike half-width; a phase-response curve at 1.5x (1 ms pulses at 10 phases); subthreshold impedance from 0.1-rheobase sinusoids; rebound after 500 ms of hyperpolarisation; and spike coincidence on the same noisy input.

## Circuits

Every chip design holds v in a switched-capacitor integrator (Cint 255 units, ASSUMED) clocked at f_v, and u in a lossy integrator (pole 1 - a h_u) that samples v after the v integrator's update in the same tick, so that u follows the new v as in the engine. The input current, less the threshold offset, comes from the host through a current DAC once per step. A comparator at +30 mV ends the spike. The designs differ in how they make the quadratic term F(v) = 0.04 v² + 5 v + 140 and in who resets the membrane.

| Class | F(v) | Reset | Chip resources per instance | Per chip |
|---|---|---|---|---|
| host/engine | the host integrates the engine form (two 0.5 ms sub-steps per step) | host | none | host |
| host/fine | the host integrates the same model at 0.05 ms (20 sub-steps per step) | host | none | host |
| lut-full | TransferFunction (8-bit SAR + the chip's LUT) over the whole v range | on chip, or written by the host | 3 op-amps, 1 comparator, 1 SAR, the LUT, 2 I/O cells | 1 (the chip's one LUT) |
| lut-split | the LUT over v < -40 mV only, through a gain stage, so that the 256 codes cover the subthreshold range where the quadratic sets the rheobase; saturates above | on chip | 4 op-amps, 1 comparator, 1 SAR, the LUT, 2 I/O cells | 1 (the LUT) |
| lut-split-pwl | as lut-split, with two rectifiers making chords of the upstroke above -40 mV | on chip or host; 16- or 12-bit DAC; refractoriness in engine steps or timed in ms (`/timed-refractory`) | 7 op-amps, 3 comparators (two in the rectifiers), 1 SAR, the LUT, 2 I/O cells | 1 (op-amps) |
| pwq | no LUT: four tangents of the quadratic (three rectifiers), one at the saddle-node, shifted to keep the rheobase | on chip | 6 op-amps, 4 comparators, 2 I/O cells | 1 (op-amps) |
| pwl1 | two tangents (one rectifier), shifted to keep the rheobase: a leaky integrate-and-fire-like control | on chip | 4 op-amps, 2 comparators, 2 I/O cells | 2 (op-amps) |

Notes on the chip-side stages:

- **Not decoded.** The TransferFunction CAM, the rectifiers, the lossy integrator's two-phase order, the comparator-controlled reset with its charge kick on u, and an analogue input from the host are not yet decoded on the Pi.Ka. Each design lists them ("Layouts not in any decoded design" in the results).
- **One LUT per chip.** The AN231E04 has one lookup table, so a LUT-based soma takes a whole chip whatever else is free (ASSUMED: one LUT per device, as the device model states).
- **Reset.** On-chip reset switches the v integrator to c and adds d to u in the tick that detects the crossing (ASSUMED layout). Host reset writes the same after the host's latency and jitter.
- **Refractoriness.** The engine blocks a crossing for round(2 ms / dt) = 2 steps after the step of a spike, which is 2 to 3 ms depending on where in the step the spike falls; the biology blocks for 2 ms from the spike. `/timed-refractory` designs have the host timestamp the comparator edge and lift the block with a timed write 2 ms later (ASSUMED, with the same jitter as the other writes).
- **Threshold offset.** The adaptive threshold and the rate homeostasis stay on the host in every design: the host counts the chip's spikes and subtracts the offset before the DAC, as the adaptive-threshold harness recommends.

## Method

The method follows the earlier kernel harnesses.

- **Suites.** Training and held-out suites use different amplitudes, durations and seed namespaces; the tests check that both are deterministic. Currents are in units of the bare model's rheobase (4 for RS).
  - **Training:** 1 s steps at 1.2, 1.6, 2.5, 4 and 6 times rheobase; a 2 s ramp to 5x; 3 s of Ornstein–Uhlenbeck current at 1.0 ± 0.6x; twelve 2 ms pulses every 250 ms at 1-4x; 500 ms of hyperpolarisation at -2x.
  - **Held-out:** steps at 1.1, 1.4, 2, 3 and 5x; a 1.5 s ramp to 4x; noise at 1.3 ± 0.8x; pulses at 1.5, 2.5 and 3.5x; hyperpolarisation at -3x.
- **Device.** Each design is simulated tick by tick, with the gain error of each term from its realised capacitor ratios and the instance's mismatch (0.1 %, 1 sigma), auto-nulled op-amp offsets, the SAR's and the comparator's offsets, noise, the measured integrator leak, the 8-bit LUT and SAR quantisation, the current DAC's resolution, clipping at the rails, and host write latency (measured, 25 µs) and jitter (20 µs, ASSUMED). The host computes the threshold offset from the chip's spikes and writes I - offset through the DAC once per step, phase-locked to the CAB clock (ASSUMED).
- **Tuning.** Every membrane clock (2, 8 and 32 kHz) and u headroom (1.25 and 2) on the training suite only, over 8 tuning instances. Each class gives an engine-first pick (designs failing the functional verdict on any instance rank below every design passing it) and a biology-first pick; when both picks are the same design it appears once.
- **Verdicts.** Held-out, over 8 other device instances. All thresholds are PROPOSED.
  - **Functional:** against the engine, with the chip's spikes counted to the engine's 1 ms steps.
  - **Biological:** against the converged model, with spike times as they fall.

    | Check | Measure | Functional | Biological |
    |---|---|---|---|
    | F-I | mean rate over each step, within one spike, and within a relative error or a horizontal shift of the target's F-I curve | 5 % or 0.05 rheobase | 10 % or 0.10 rheobase |
    | First ISI | error of the first interspike interval at each step | 1 ms + 10 % | 1 ms + 15 % |
    | Latency | first-spike latency at each step | 2 ms + 5 % | 3 ms + 10 % |
    | Adaptation | adaptation index (steps with at least four ISIs on both sides) | 0.05 | 0.10 |
    | Bursting | fraction of ISIs under 8 ms | 0.10 | 0.15 |
    | Rheobase | current at the ramp's first spike, in rheobases | 0.05 | 0.05 |
    | Spike timing | coincidence on noise (spikes within ± 2 ms) | at least 0.8 | at least 0.7 |
    | All-or-none | pulses whose response differs | 10 % | 10 % |
    | Rebound | spikes after release from hyperpolarisation, difference | 0 | 1 |
    | Headroom | ticks with u at a rail | 0.1 % | 0.1 % |

## Findings

All findings are SIMULATED unless marked otherwise. Numbers are for the default preset (RS) unless stated; the FS and IB summaries are in the results directory.

### 1. A chip soma passes the biological verdict at 32 kHz, once refractoriness is timed in milliseconds

`lut-split-pwl/chip-reset/timed-refractory`, tuned for biology, passes the biological verdict on 8/8 held-out instances (worst ratio 0.87). Against the converged model it has no F-I error beyond the allowance, first ISI at 0.46 of its allowance, rheobase within 0.043 rheobase, first-spike latency at 0.08 of its allowance, adaptation index within 0.008, every pulse response right, no rebound difference, and spike coincidence on held-out noise of at least 0.85. It uses 7 op-amps, 3 comparators, 1 SAR and the chip's LUT: one soma per chip.

Two changes made the difference, both found by probing single instances:

- **Refractoriness.** The same circuit with the engine's step-counted refractoriness fails: at 5 times rheobase the converged model's first ISI is 2.6 ms, just above the 2 ms refractory period, and a step-counted block (2 to 3 ms) swallows the second spike whenever the first falls early in its step. On one instance the first ISI became 5.2 ms. Timing the block in milliseconds from the spike removes this.
- **Tuning each pick on its own verdict.** Ranking candidates by the worst ratio over both verdicts kept the biology-first picks at 8 kHz or below, because the engine and the converged model are further apart than the biological limits allow (the engine fails the biological verdict itself, finding 3). Each pick is now ranked on its own verdict's ratio.

It fails the functional verdict (0/8): it follows the converged model, not the engine's 1 ms Euler integration. No single design passes both.

### 2. For the engine form, the host is cheaper; chip designs pass only at the edge

`lut-split/chip-reset` (engine-tuned, 32 kHz) passes the functional verdict on 8/8 instances (worst ratio 0.90), and `lut-split-pwl/host-reset` (engine-tuned, 2 kHz) on 8/8 (0.91). Both take a whole chip for a computation the host does exactly in two Euler sub-steps (`host/engine` passes with ratio 0.00). Where the engine form is wanted, it should stay on the host.

The other forms fail both verdicts:

- **lut-full:** 256 codes over the whole -92..35 mV range leave about 0.5 mV per code; the saddle-node region that sets the rheobase gets a handful of codes, and the stage's own rheobase is 4.57 instead of 4 (F-I 12x its allowance).
- **lut-split without chords:** the LUT saturates above -40 mV, so the upstroke takes about 3 ms instead of a fraction of one and every spike is late (coincidence against the biology 0.06).
- **pwq and pwl1:** piecewise-linear tangents keep the rheobase by construction but change the dynamics near threshold. pwq fails F-I by 3-6x its allowance and loses spike timing (coincidence 0.03-0.16); pwl1, the integrate-and-fire-like control, fails likewise. They are reported, not recommended.

### 3. The engine's 1 ms integration fails the biological verdict

`host/engine` against the converged model: spike coincidence 0.69 on held-out noise, first ISI 1.8x its allowance (the engine's ISIs are quantised to 1 ms steps, and the 0.5 ms Euler sub-steps lengthen the upstroke), F-I and rheobase within limits. `host/fine` (the same model at 0.05 ms on the host) passes it on 8/8 with ratio 0.10. Integration at dt = 1 ms moves about 30 % of spikes by more than 2 ms. That is an engine-fidelity item, not a device one.

### 4. The engine's soma is far from a conductance-based RS neuron (references only)

The same protocol run on the engine, the converged Izhikevich model and Pospischil's RS cell, in each model's own rheobase units (no device):

| Measure | Engine (dt 1 ms) | Converged Izhikevich | Pospischil RS |
|---|---|---|---|
| rheobase, 1 s steps | 2.65 model units | 2.65 model units | 1.77 µA/cm² |
| steady rate at 1.5 / 2 / 3 / 4x rheobase (Hz) | 4 / 10 / 14 / 18 | 4 / 8 / 14 / 20 | 18 / 40 / 90 / 130 |
| initial rate at 2x (Hz) | 11.5 | 12.2 | 81.8 |
| adaptation index at 2x | 0.11 | 0.13 | 0.33 |
| first-spike latency at 1.5x / 3x (ms) | 9.5 / 4.5 | 9.0 / 4.2 | 17.0 / 6.5 |
| spike half-width (ms) | none (reset within the step) | 0.17 (upstroke only) | 0.72 |
| phase-response curve at 1.5x | type II (early pulses delay) | type II | type I (advances only) |
| subthreshold resonance | 20 Hz, Q 1.31 | 20 Hz, Q 1.31 | none (low-pass; peak 2 Hz, Q 1.02) |
| impedance at 1 Hz (mV per rheobase) | 3.45 | 3.45 | 17.0 |
| rate on noise, 1.2 ± 0.6 rheobase (Hz) | 7.0 | 7.0 | 17.4 |

Spike coincidence on the same noise: engine against converged 0.71; either against Pospischil RS 0.26.

What this means for biomimicry:

- **Firing rates are 4-7x lower** at the same multiple of rheobase. Most of this is the engine's adaptive threshold (0.5 per spike, tau 200 ms) and its rate homeostasis toward 3 Hz, which hold the steady rate far below a cortical RS cell's; the conductance model adapts only through its M current.
- **Wrong excitability class.** The Izhikevich RS parameters (a 0.02, b 0.2) give a resonant, type II neuron: a 20 Hz subthreshold resonance and a phase-response curve with delays. Pospischil's RS cell is an integrator (type I, low-pass). This changes how the neuron synchronises with others, and so any account of learning through the phase interplay of assemblies.
- **About 5x lower input impedance** per rheobase: small inputs move the engine's membrane less.
- **No spike shape.** The engine resets at 30 mV within a step; spike width and the afterhyperpolarisation do not exist in the engine, so nothing downstream can depend on them.

These are departures of the engine's model, not of the chip. They are PROPOSED engine-fidelity items for the user to decide; the engine is not changed here.

### 5. The conductance-based neuron on AN231E04s: eight chips, and 8 bits are not enough

The Pospischil model needs eight voltage-dependent functions (alpha and beta for m, h and n, plus the M-current's p_inf and 1/tau_p), five integrators (V, m, h, n, p) and about a dozen products. Each function takes a TransferFunction CAM with the chip's one LUT, so the dynamic form needs eight chips per neuron, with V distributed to every chip. Three chip forms were tried, plus a control:

- **dynamic:** every gate integrated (8 LUT functions, 30 op-amps, 20 SARs): 8 chips;
- **m-instant:** m replaced by its steady state m_inf^3 (7 functions): 7 chips;
- **mux4:** as m-instant with four 64-entry tables time-multiplexed through each LUT: 4 chips (op-amp bound);
- **ideal Euler (control, not a design):** the dynamic form with exact functions and products, Euler at the chips' 100 kHz clock, no device errors.

The control passes the biological verdict on 8/8 instances (F-I and rheobase exact, half-width within 1.8 %, coincidence 0.95). So forward Euler at 100 kHz is accurate enough, and every failure of the chip forms comes from the device. All chip forms fail on 8/8 instances: the dynamic form's rheobase is 13.9 % off and its spike timing collapses (coincidence 0.21); the m-instant forms do not spike at the reference rheobase at all (rheobase error 133–139 %).

The cause is 8-bit linear quantisation of quantities that span several decades. The sodium window current that sets the rheobase flows between about -60 and -50 mV, where m_inf is 0.007–0.049: under one to six codes of an 8-bit operand (1/127 per code). m_inf^3 there is 3e-7 to 1e-4, and stays below one code (0.008) up to -41 mV, so a LUT holding m_inf^3 cannot represent the window current at all. Representing the conductance model on this device would need either more resolution in the products and tables (m_inf^3 at -55 mV is 7e-6 of full scale, one code of a 17-bit table) or a log-domain representation of the gates, which the AN231E04's linear SAR does not offer.

### 6. FS and IB: no chip design passes, and the verdict needs finer integration than 0.05 ms

For FS and IB no on-chip design passes the biological verdict on every instance. The closest for FS is `lut-split-pwl/chip-reset` (and its 12-bit variant), bio-tuned at 8 kHz, on 6/8; the timed-refractory variant reaches 3/8. For IB none passes on any instance. Even the host at 0.05 ms (`host/fine`) fails against the 0.005 ms reference for both (worst ratio 3.27 for FS, from adaptation and first ISI; 1.15 for IB, from first ISI): at high rates and in bursts, ISIs of a few ms sit close to the 2 ms refractory period, where small timing errors change which spikes occur. The FS and IB verdicts therefore need either finer chip integration or a review of the first-ISI and adaptation limits for these presets (PROPOSED; for the user to decide).

The engine's FS preset is closer to Pospischil's FS cell than RS is to RS: both are type I. It still fires at a third of the conductance model's rate at 2x rheobase (24 against 76 Hz), resonates at 30 Hz where the conductance model is low-pass, and keeps the same 6-chip conductance-based design failing at 8 bits (rheobase 23 % off) while the ideal control passes.

## Recommended designs

- **Biological soma on the chip: `lut-split-pwl/chip-reset/timed-refractory` at 32 kHz.** The membrane's v integrator, the quadratic term from the chip's LUT over v < -40 mV through a gain stage, two rectifiers making the upstroke above -40 mV, the u section at about 2.5 kHz, a comparator reset with a charge kick on u, and the host keeping the adaptive threshold and timing the 2 ms refractory period. One per chip (7 of 8 op-amps; the chip's one LUT). It passes the biological verdict on 8/8 held-out instances and not the functional one. Seven of its layouts are not in any decoded design (listed in the results), so it needs the hardware steps below before it can be built.
- **Engine-form soma: the host.** `host/engine` is exact and costs two Euler sub-steps per step; the chip designs that pass the functional verdict take a whole chip each and pass only at the edge (ratio 0.90-0.91).
- **Not recommended:** lut-full, lut-split without chords, pwq and pwl1 (fail both verdicts), and every conductance-based chip form (finding 5).

Packing is not possible for the recommended design: it fills a chip by op-amps and needs the one LUT. A Pi.Ka (four chips) carries four biological somas.

## Proposed engine-fidelity items (for the user to decide)

- **Integration step.** The engine's 1 ms Euler integration fails the biological verdict against its own model converged (coincidence 0.69-0.71). Twenty 0.05 ms sub-steps pass it (`host/fine`); the cost is ten times the current soma arithmetic.
- **Refractoriness in milliseconds.** Counting the refractory period in steps makes it 2-3 ms depending on spike phase; the biology's is 2 ms from the spike.
- **Excitability class and rates.** The RS preset is a resonator (type II PRC, 20 Hz resonance) with rates 4-7x below a conductance-based RS cell's under the engine's threshold adaptation and homeostasis. A type I parameter set, or a conductance-based soma on the host, would bring the rates, the PRC and the impedance closer.

## Open items

- **Hardware steps (one decoded byte off design at a time).** Decode, in this order: the analogue input from the host; the comparator output to the host; the TransferFunction CAM inside an integrator loop with the gain-and-offset stage; the rectifier CAMs as PWL segments; the lossy integrator sampling after the v update; the comparator-controlled reset with the kick on u. Then measure the timed refractory write's jitter.
- **The verdicts and their limits are PROPOSED.** In particular the first-ISI allowance (1 ms + 15 %) decides the refractory finding; the user should confirm it.
- **Pospischil parameters** are as cited from the paper and are to be checked against its table. IB, CH and LTS have no conductance-based match here.
- **Conductance-based form.** A 16-17-bit or log-domain gate representation (another device, or the host) is needed; not pursued here.
- **FS and IB on chips.** No design passes yet (finding 6); the limits for burst and high-rate ISIs need review first.
- **Synaptic input** enters as a current; conductance-based synaptic input on the soma is not modelled.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel soma --out D [--preset RS|FS|IB|CH|LTS]
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8). The summaries in [results/soma-2026-12-09](results/soma-2026-12-09/) reproduce byte for byte.
- **Presets.** `--preset FS` and `--preset IB` give `summary-preset-FS.md` and `summary-preset-IB.md`. FS is compared with Pospischil's FS cell. IB has no conductance-based match here (Pospischil's IB model adds an L-type Ca2+ current, not modelled), so its summary compares the engine with the converged model only.
- **Run time.** About half a minute per preset on 16 threads; the conductance-based reference and its chip designs take most of it.
- **Output.** `D/report.json` and `D/summary.md`.
