# Faster than biological time and time-multiplexing on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this study. It reruns the six kernel harnesses ([synaptic filter](kernel-synaptic-filter.md), [NMDA gate](kernel-nmda-gate.md), [active dendrite](kernel-active-dendrite.md), [adaptive threshold](kernel-adaptive-threshold.md), [short-term plasticity](kernel-stp.md), [soma](kernel-soma.md)) unchanged on a time-scaled device model, in `crates/aarnn-ames/src/time_multiplex.rs`. The measured inputs are the harnesses' own: the Pi.Ka host write latency (25 µs) and update-frame costs from `pika serve` on crowpi2, the integrator leak bound (2 ± 2 Cout units × Hz) and the 62.7 Hz CAB clock floor. Everything else is ASSUMED, and every metric and verdict is PROPOSED. This is not a provenance record.

## Question

The human brain has 86.1 ± 8.1 billion neurons (Azevedo et al. 2009, *J Comp Neurol* 513:532–541; isotropic fractionator, four adult male brains). One AN231E04 holds a handful of kernel instances at most. Can a kernel circuit run faster than biological time, so that one physical circuit serves several virtual neurons or synapses within the network's biological time step? If so, by how much, and what does that do to a human-scale bill of materials?

Three questions per kernel:

1. **Acceleration.** What is the largest speed-up K at which an on-chip design still passes both verdicts (functional against the engine, biological against the converged reference) on all 8 held-out `--device pika-measured` instances? What binds at the next K up?
2. **Multiplexing.** How many virtual instances M can one circuit serve once state save and restore are costed? The AN231E04 cannot read or write a capacitor's state directly.
3. **Scale-up.** Chips, power and host I/O for 86.1e9 neurons, with and without acceleration and multiplexing, next to one chip per kernel instance.

Biomimicry is the aim. No kernel's biology is simplified here to make it fit: a kernel that fits only by losing biology is reported as not fitting.

## Method

### Acceleration: an equivalent time-scaled device

A switched-capacitor kernel run K times faster keeps every per-tick quantity: capacitor ratios, poles per tick, LUT codes, rails. Only what is fixed in absolute time changes. Run with every clock raised K times, it behaves exactly as the same kernel at biological speed on a *time-scaled device*:

| Device figure | On the time-scaled device | Why |
|---|---|---|
| ACLK (16 MHz) and its even-divider lattice, CAB clock floor (62.7 Hz) and ceiling, comparator clock limit | divided by K | a real clock f is f / K in biological time |
| integrator leak G (2 ± 2 Cout units × Hz, measured bound) and its spread | divided by K | it acts as G / f per tick, and f is K times higher |
| noise density (300 nV/√Hz) | times √K | per-tick noise grows as the square root of the clock |
| comparator extra delay, auto-null time, reconfiguration times, host write latency and jitter | times K | fixed in seconds, K times longer in biological time |

The experiment reruns each kernel harness, unchanged and with its own verdicts and thresholds, on that device for K = 1, 2, 4, … 4096. K max is the largest K, unbroken from 1, at which some on-chip design (a design with at least one section on the chip) passes both verdicts on all 8 held-out instances. The design may change with K, as the harness picks the first passing candidate in its own order. Host-only designs are not counted.

Two limits the harnesses do not model are checked at each K: the 8-bit SAR behind the TransferFunction and Multiplier CAMs (ASSUMED 1 MS/s, against the design's fastest CAB clock times K), and the external converters (per-step writes and reads times 1000 times K, against ASSUMED 1 MS/s parts).

**What binds.** At the first K where the biological design fails, the harness reruns five more times, each with one group of factors kept at the last passing K: the clock lattice (ACLK, CAB floor and ceiling), the comparator, the leak, the noise, and the host timing (latency, jitter, auto-null and reconfiguration). A group binds if keeping it alone restores both verdicts on every instance. If no group alone does, the summary says "no single factor" and lists what each ablation recovers. A converter or SAR limit is named directly.

**Two host paths.**

- *Measured Pi.Ka path*: write latency 25 µs and update frames of 53–107 µs (the worst is used), 885 frames/s sustained (MEASURED, crowpi2, 5 Dec 2026); jitter 20 µs 1-sigma (ASSUMED); one SPI bus for a stack of 8 HATs, 32 chips (UNVERIFIED stack); external 1 MS/s DAC and ADC with a 10 µs read (ASSUMED: the Pi.Ka has no ADC path).
- *Timed sequencer* (ASSUMED): an FPGA or MCU per chip that clocks DAC writes, ADC reads and update frames itself: 1 µs latency, 50 ns jitter, 5 µs per update frame (the datasheet's "a few µs"), 10^5 frames/s, 1 MS/s converters.

### Multiplexing: what a state swap costs

The AN231E04 cannot read or write an integrator's state directly. To serve several virtual instances, one circuit runs instance A for a segment of T_seg biological ms (T_seg / K in real time), saves its states, restores B's, runs B, and so on (temporal batching). In one real T_seg it serves

```text
M = min( T_seg / (T_seg / K + n_active x t_swap),        time
         frames per chip per T_seg / (n_active x frames per swap),   update frames
         1 + held states that fit in spare op-amps / n_active )      held sections only
```

where n_active is the instances already packed on the chip, whose bursts run in parallel and whose swaps run in series (one ADC, one bus). Three restore strategies:

| Strategy | Save | Restore | Swap time per state |
|---|---|---|---|
| drive to state | output cell + external ADC | switch the section to a fast tracking configuration, drive the value through the input DAC, switch back (two update frames) | ADC read + 2 frames + 1 DAC sample + 2 µs |
| reset and re-integrate | output cell + external ADC | reset the integrator (one frame), drive the saved value at the input until the section settles to half an 8-bit LSB (ln 512 = 6.24 time constants at K × speed) | ADC read + 1 frame + 6.24 τ_max / K |
| held sections | none: the waiting instance's states stay on spare op-amps | reroute (one frame) | 1 frame |

None of these configurations is decoded: the tracking configuration, the reset and the switched routing between op-amps are ASSUMED layouts.

**Swap errors.** A swap is not free in accuracy either. Each one leaves a gain error, an offset and a random error in the state, and a state with time constant τ swapped every T_seg accumulates them:

```text
d       = exp(-T_seg / tau)                     decay between swaps
g       = d (1 + gain error)                    decay with one swap
tau_eff = -T_seg / ln g                         effective time constant
state   = offset / (1 - g) + sigma / sqrt(1 - g^2)     bias + random walk, fraction of full scale
```

So a slow state swapped often turns a small gain error into a large time-constant error: the error is about gain × τ / T_seg. The per-swap errors are ASSUMED:

| Strategy | Gain error | Offset | Random |
|---|---|---|---|
| drive to state, reset and re-integrate | 1e-4: the host calibrates the round-trip gain of output cell, ADC, DAC and tracking stage at startup | half a 16-bit LSB, also calibrated | 16-bit ADC and DAC quantisation, and 300 nV/√Hz over the ADC's 500 kHz band |
| held sections | 2 × 0.1 %: two capacitor transfers, each with the harnesses' ratio mismatch, out of the host's reach and uncorrected | 2 × 250 µV auto-nulled offset | the op-amp noise over the fastest CAB clock's band, twice |

M counts only if the slowest state stays within a PROPOSED swap budget: at most 1 % error on its effective time constant and 1 % of full scale on its value. That is one fifth of the harnesses' 5 % tolerances, which leaves the rest for the device errors the harnesses already count. **The harness verdicts were not rerun with swap errors injected** (an open item), so every M > 1 is an estimate, not a verdict.

**Causality.** Temporal batching keeps the network causal only if a segment is no longer than the shortest delay between neurons that talk within it. The engine's step (1 ms) is the shortest delay it can rely on, so T_seg = 1 ms is the only segment length that is biomimicry for recurrent circuits. Longer segments are shown, marked †, as what batching would give if the circuits in one batch did not talk to each other within it (for example feed-forward layers, or neurons on different chips with longer axonal delays).

**Stateless stages.** A stage with no state behind it (the TransferFunction LUT, a Multiplier, a comparator) has nothing to swap. Each evaluation costs one input write, one SAR conversion and one output read, so one stage serves as many instances per step as the slowest of those allows.

### Scale-up

One instance of each on-chip kernel per neuron, as the engine keeps them: the synaptic filter, NMDA gate and active dendrite per neuron site, short-term plasticity per presynaptic neuron, the adaptive threshold and the soma per neuron. Synapses are weights the host sums. Biology keeps a release state per synaptic terminal, so short-term plasticity is also shown per synapse. Only designs that pass both verdicts are used; a kernel with none stays on the host.

Three columns per kernel: one instance per chip (the baseline), packing alone (the harness's instances per chip, K = 1, M = 1), and packing with K max and the best strategy at T_seg = 1 ms and 10 ms. Power is 3.3 V × (4.6 mA + 5.2 mA per op-amp in use), capped at 0.25 W per chip (the datasheet fit the AMES resource model uses), and is ASSUMED independent of the clock. Host I/O is the per-step converter samples (writes and reads), which neither K nor M reduces, and the synaptic events the hosts must add up: 1e14 to 1e15 synapses (ASSUMED range) at 0.1 to 10 Hz mean rates.

## Answer in brief

All SIMULATED; every number below rests on the ASSUMED items in the method and in the summary's assumptions list.

- **Acceleration works, within limits.** On the measured Pi.Ka path most kernels hold both verdicts to K = 8. The host's 20 µs jitter and 25 µs latency become 160 µs and 200 µs of biological time, and at K = 16 they break the one-step timing the harnesses check. With an ASSUMED per-chip timed sequencer the kernels hold to K = 64–512. There the clock lattice, the noise and the external converters' 1 MS/s bind.
- **Multiplexing mostly does not.** One circuit serving several neurons needs a state swap at every segment boundary. Swapping once per engine step is the only rate that keeps a recurrent network causal. At that rate, a 1e-4 round-trip gain error stretches a 100 ms time constant by 1 %. So every kernel with a state of about 100 ms or slower fails the PROPOSED swap budget at T_seg = 1 ms: the synaptic filter (NMDA, 100 ms), the NMDA gate, the active dendrite (calcium, 120 ms), the adaptive threshold (200–2000 ms) and short-term plasticity (200–800 ms). They fail even though timing alone would allow M = 16–25. Only the biology-tuned soma (slowest state u, 50 ms) multiplexes, at M = 6. On the measured Pi.Ka path, nothing multiplexes at any segment up to 50 ms. Its 885 update frames/s, shared by 32 chips, give 0.03 frames per chip per millisecond.
- **Temporal batching gives large M only by breaking causality.** With 10 ms segments, M reaches 50–162 per kernel with the sequencer (7 for the soma). But neurons that talk to each other within a segment then see each other's output up to 10 ms late. That is not biomimicry for recurrent circuits.
- **Human scale.** One instance of each of the six kernels per neuron needs 5.2e11 chips at one instance per chip. Packing alone brings that to 3.4e11 chips (27–29 GW, 8.6e10 Pi.Ka HATs). Causal multiplexing brings it to 2.7e11 chips at best (19 GW). Non-causal 10 ms batching gives 1.5e10 chips (1.8 GW). Host I/O does not shrink with K or M: 1.4e15 converter samples/s. Neither do the 1e13–1e16 synaptic events/s.

## Findings

### 1. Acceleration per kernel

K max is a power of two; the true limit lies between K max and 2 K max. "Binds" is the ablation result at 2 K max: the factor that, kept at K max, alone restores the verdicts.

| Kernel | Measured Pi.Ka path: K max, both verdicts (design) | Binds at 2 K max | Timed sequencer (ASSUMED): K max, both verdicts (design) | Binds at 2 K max |
|---|---|---|---|---|
| synaptic filter | 8 (step-locked/host-sum/16-bit/synced) | host latency and jitter | 128 (step-locked/analogue-sum/16-bit/synced) | no single factor. Keeping the clock lattice restores the functional verdict and 7/8 biological; noise 5/8; host timing 3/8 |
| NMDA gate | 8 (host-gate/16-bit/synced, engine form) | no single factor. Keeping host timing restores the functional verdict and 7/8 biological | 64 (bio/host/16-bit/synced, the Jahr–Stevens form) | clock lattice |
| active dendrite | 512 (host-trigger/12-bit/synced/ca-input), see the caveat below | input DAC at 1 MS/s (ASSUMED) | 512 (host-trigger/12-bit) | input DAC at 1 MS/s (ASSUMED) |
| adaptive threshold | 8 (cascade/clamp/16-bit/synced) | host latency and jitter | 512 (split/clamp/16-bit/synced) | input DAC at 1 MS/s (ASSUMED) |
| short-term plasticity | 8 (split/u-on-chip/16-bit/synced) | host latency and jitter | 256 (host-jump/16-bit/synced) | input DAC at 1 MS/s (ASSUMED) |
| soma | none: no design passes both at any K, as at K = 1 | (the harness's own finding) | none | |
| soma, biological verdict alone | 4 (lut-split-pwl/chip-reset/timed-refractory/bio-tuned) | leak, or noise, or host timing: any one of them kept restores it | 8 (the same design) | clock lattice: its 32 kHz clock no longer sits on the 16 MHz / K even-divider lattice |

Notes:

- **Soma.** No soma design passes both verdicts, at K = 1 or any other K. The engine's 1 ms Euler integration itself fails the biological verdict (see [kernel-soma.md](kernel-soma.md), finding 3), so a design either follows the engine or follows the converged model. Biomimicry is the aim, so the biology-tuned design is the one carried forward here, marked "biological verdict only". The engine-form soma (functional verdict only) reaches K = 8 on the measured path and 512 with the sequencer, but it is not biomimicry, and the soma doc already recommends keeping it on the host.
- **NMDA gate.** For the biology-form classes (bio/host, bio/lut) the harness's functional verdict is against the Jahr–Stevens biology, not the engine (see [kernel-nmda-gate.md](kernel-nmda-gate.md)). With the sequencer, the engine-form gate holds both verdicts only to K = 8; from K = 16 to 64 only the biological form does.
- **Active dendrite on the measured path (caveat).** At K = 512 the Pi.Ka's 25 µs latency is 12.8 ms of biological time, and its 20 µs jitter is 10 ms. The harness still passes the design, because its biological checks are steady-state plateau curves, onset current on a slow ramp, and time constants (120 and 350 ms). None of them times a plateau's onset in milliseconds. In a network the dendrite's boost would reach the soma about 13 steps late. Within one step of latency plus 3 sigma of jitter, the measured path gives K ≤ 8 for this kernel too. A timing check is PROPOSED below. The converters for K = 512 (512 k samples/s per instance) are ASSUMED external parts the Pi would have to drive; the Pi.Ka path itself has been measured only at 885 update frames/s.
- **What binds, overall.** On the measured path the binding factor is the host: write jitter, and the step-locked hold window that jitter shrinks. With a sequencer:
  - The clock lattice binds the fast-clocked designs (NMDA gate, soma). At 16 MHz / K, the even dividers can no longer place a 1–32 kHz CAB clock exactly on the step.
  - Noise and the lattice together bind the synaptic filter.
  - The 1 MS/s external converters bind everything else, from K = 256–512.
  - The leak never binds alone: dividing it by K only helps.
  - The comparator never binds.

### 2. Multiplexing per kernel

At T_seg = 1 ms, the only segment length that keeps a recurrent network causal:

| Kernel | Slowest state (ms) | Measured Pi.Ka path: M | Sequencer: M from timing alone | Sequencer: M with the swap budget | Swap error on the time constant (drive to state) | Gain error the budget allows per swap |
|---|---|---|---|---|---|---|
| synaptic filter | 100 (NMDA) | 1 (update frames) | 16 | 1 | 1.01 % | 9.9e-5 |
| NMDA gate | 100 | 1 (update frames) | 16 | 1 | 1.01 % | 9.9e-5 |
| active dendrite | 120 (calcium) | 1 (update frames) | 16 | 1 | 1.21 % | 8.3e-5 |
| adaptive threshold | 200 (sequencer design), 2000 (measured-path cascade) | 1 (update frames) | 16 | 1 | 2.0 %, 25 % | 5.0e-5, 5.0e-6 |
| short-term plasticity | 800 (sequencer design), 200 (measured-path design) | 1 (update frames) | 25 | 1 | 8.7 %, 2.0 % | 1.2e-5, 5.0e-5 |
| soma (biological verdict only) | 50 (u) | 1 (update frames) | 6 | **6** | 0.50 % | 2.0e-4 |

What the table says:

- **Integrator-heavy kernels do not multiplex.** Saving and restoring a state through the host costs little time with a sequencer (14–42 µs per swap). But every swap multiplies the state by the chain's round-trip gain. A state with time constant τ, swapped every T_seg, turns a gain error g into a time-constant error of about g τ / T_seg. Every kernel but the soma has a state of 100 ms or more. At T_seg = 1 ms that needs a round-trip gain held to 1e-4 or better, and to 5e-6 for the adaptive threshold's homeostasis, from an 8-bit analogue chip plus external converters, at every swap, over temperature. The 1e-4 assumed here is already optimistic. The results for the synaptic filter and the NMDA gate (1.01 % against a 1 % budget) are at the edge: with a gain calibrated to 5e-5 they would multiplex at M = 16. That calibration is not something the chip has shown.
- **Held sections are worse.** Parking a waiting instance's states on spare op-amps avoids the host. But each swap is two uncorrectable capacitor transfers (2 × 0.1 % mismatch). At 1 ms the time-constant error is then 11 % (soma) to 67 %, and unbounded for the slowest states. Spare op-amps would hold one to three waiting instances, and the soma has none spare.
- **Reset and re-integrate does not pay.** Waiting 6.24 τ / K to settle takes 1.5–39 ms of real time per swap. That is longer than a 1 ms segment for every kernel, and gives M = 2 at most at 10 ms.
- **The soma multiplexes, with a caveat.** Its slowest state u (50 ms) stays within the budget at M = 6 (sequencer, drive to state). But the swap model treats each state as a decaying one. The membrane v is excitable: near threshold, a 0.15 % state error moves the next spike, and the decay model does not capture that. This M is the least trustworthy in the table and needs the harness verdict with swap errors injected.
- **The measured Pi.Ka path cannot swap at all.** Every strategy needs at least one update frame per swap. The Pi.Ka sustains 885 frames/s on one SPI bus shared by up to 32 chips (stack UNVERIFIED), which is 0.03 frames per chip per millisecond. Multiplexing on the Pi.Ka path needs a per-chip sequencer or a far faster bus.
- **Stateless stages multiplex almost freely.** A LUT, Multiplier or comparator with no state behind it, such as the NMDA Mg2+ block B(V)(E − V) or the soma's quadratic, serves 1000 evaluations per 1 ms step with the sequencer (bound: the ASSUMED 1 MS/s SAR) and 100 on the measured path (bound: the 10 µs read). That is cheap but rarely useful. A stateless function evaluated at the host's request is what the host computes exactly anyway: the NMDA and soma docs already recommend the host for these. It pays only when its inputs and outputs stay analogue on the chip, and then its state-holding neighbours do not multiplex.
- **Temporal batching.** With longer segments the gain error matters less (≈ g τ / T_seg), and M grows with the segment: at T_seg = 10 ms the sequencer gives M = 50 (NMDA gate) to 162 (active dendrite, adaptive threshold), and 7 for the soma. But a 10 ms segment means neurons in the same batch see each other's output up to 10 ms late. That is not biomimicry for recurrent circuits (marked † in the summary). It could serve feed-forward stages, or neurons whose real axonal delays between batches exceed the segment; that is an open item.

### 3. Human-brain bill of materials

For 86.1 ± 8.1 billion neurons (Azevedo et al. 2009), with one instance of each of the six kernels per neuron, as the engine keeps them. Every chip and power figure scales with the neuron count (± 9.4 %). Power counts the AN231E04s only (3.3 V × (4.6 mA + 5.2 mA per op-amp), capped at 0.25 W, ASSUMED clock-independent). It does not count converters, sequencers or hosts.

| Configuration | Chips | Pi.Ka HATs (4 chips) | Stacked Pis (8 HATs, UNVERIFIED) | HAT cost (US$, SECONDARY) | Chip power |
|---|---|---|---|---|---|
| one kernel instance per chip (baseline) | 5.2e11 | 1.3e11 | 1.6e10 | 2.0e13 | 30–31 GW |
| packing (the harnesses' instances per chip), K = 1, M = 1 | 3.4e11 | 8.6e10 | 1.1e10 | 1.3e13 | 27–29 GW |
| measured Pi.Ka path, K max, causal (T_seg = 1 ms) | 3.4e11 | 8.6e10 | 1.1e10 | 1.3e13 | 27 GW |
| timed sequencer, K max, causal (T_seg = 1 ms): only the soma multiplexes | 2.7e11 | 6.8e10 | 8.5e9 | 1.1e13 | 19 GW |
| timed sequencer, K max, 10 ms batches (not causal for recurrent circuits) | 1.5e10 | 3.7e9 | 4.6e8 | 5.8e11 | 1.8 GW |

- **Neurons per board.** One Pi.Ka HAT holds about one neuron's six kernels (packing, or causal multiplexing), and a stacked Pi about 8–10. With 10 ms batches it is 23 per HAT and 185 per stacked Pi.
- **Host I/O.** Every kernel needs its per-step inputs written and outputs read, which neither K nor M reduces: 1.4–1.5e15 converter samples/s, or 1.4–1.5e9 converters at 1 MS/s.
- **Synapses.** The hosts must add up 1e13 to 1e16 synaptic events/s, for 1e14–1e15 synapses (ASSUMED range) at 0.1–10 Hz mean rates. That is digital work on the host, untouched by the FPAAs.
- **Short-term plasticity per synapse.** Biology keeps a release state per terminal, the engine one per presynaptic neuron. Kept per synapse, short-term plasticity alone needs 3.3e13–3.3e14 chips (measured-path design, 3 per chip) or 1e14–1e15 (sequencer design, 1 per chip), causally. That is 100 to 1000 times the whole per-neuron bill.
- **The baseline the brain sets.** The brain runs on about 20 W (commonly cited, not checked here). Every configuration above is 8 to 9 orders of magnitude above it. Acceleration and causal multiplexing recover about 1.3x over packing alone (sequencer); non-causal batching about 23x.

So time-multiplexing on the AN231E04 does not change the scale of the problem. The chip count is set by the number of states that must persist, and those states can only be swapped cheaply in time constants of a few times the segment length. The chip's integrators cannot be read or written directly. The path to the human brain through this device is therefore more chips, or FPAA parts with directly addressable state (a sample-and-hold bank or a state DAC/ADC per integrator), not faster clocks.

## Hardware layouts that would need decoding

None of this was tried on hardware; no hardware action was taken. Each item would be decoded on the Pi.Ka under the standing rule: at most one decoded byte off a verified design at a time, verified and restored before the next.

1. **State readout.** Route an internal `FilterBilinear` section's output to an output cell, and read it through an external ADC (the Pi.Ka has none). Needed by every save.
2. **Tracking configuration (drive to state).** Find which capacitor-code and switch bytes turn a section into a fast follower of its input and back, and whether one update frame does it glitch-free.
3. **Integrator reset (reset and re-integrate).** The reset control of a section, if the CAM exposes one.
4. **Held-section routing.** A GainSwitch, or routing switches, that move a section's input between op-amps in one update frame.
5. **Update-frame rate from a sequencer.** The 5 µs per frame (the datasheet's "a few µs") is ASSUMED. Only 53–107 µs through `pika serve` is measured.
6. **SAR rate.** The TransferFunction and Multiplier CAMs' conversion rate (ASSUMED 1 MS/s). These CAMs are not yet decoded either.

## Proposed changes (for the user to decide)

No existing verdict or metric was changed. Proposed:

1. **Swap budget (new, PROPOSED).** A multiplexed state may lose at most 1 % on its effective time constant and 1 % of full scale on its value to swapping. That is one fifth of the harnesses' 5 % tolerances.
2. **Swap-error injection in the harnesses (PROPOSED).** Give each harness simulator an option to perturb every state at each segment boundary, by the strategy's gain, offset and random error. The existing verdicts then decide M > 1, instead of the budget estimating it.
3. **A timing check for the active dendrite (PROPOSED).** The latency of the plateau's onset after a current step, against the engine's, in milliseconds. It would close the gap that lets the measured path pass at K = 512.
4. **A host-loop rule for all harnesses (PROPOSED).** A design whose host closes a loop every step should get a hardware-rule violation when host latency plus 3 sigma of jitter exceeds one step. Today only the hold window (6 sigma of jitter) is checked, and latency alone can grow to many steps.

## Open items

- **Swap errors are not in the verdicts.** Every M > 1 is an estimate (see proposal 2). The soma's M = 6 especially: its excitable membrane is not a decaying state.
- **Assumed hosts.** The timed sequencer is entirely ASSUMED. The measured path's converters, its jitter and its 8-HAT stack are ASSUMED or UNVERIFIED.
- **Power.** Running the op-amps K times faster may need more bias current than the datasheet fit assumes (ASSUMED clock-independent).
- **Longer segments where biology allows them.** Interareal axonal delays of several milliseconds could allow 2–10 ms segments between batches that only talk across such delays. This needs a network-level model of which neurons share a batch.
- **Coverage.** Only the engine defaults were swept (time constants, presets, sensitivity); the GA's corners were not. K is swept in powers of two only.
- **The brain-power comparison** (about 20 W) is a commonly cited figure, not a result of this study.


## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    experiment time-multiplex --out D
```

- **Determinism.** The run is deterministic from `--seed` (default 1), over `--device-seeds` held-out instances (default 8). Two runs give byte-identical `report.json` and `summary.md`; [results/time-multiplex-2026-12-09/summary.md](results/time-multiplex-2026-12-09/summary.md) reproduces byte for byte.
- **Options.** `--kernel NAME` (repeatable: synaptic-filter, nmda-gate, active-dendrite, adaptive-threshold, stp, soma) sweeps a subset; `--k-max` caps the sweep (default 4096).
- **Re-analysis.** `--from-report D/report.json --out E` reruns the multiplexing, scale-up and summary on saved sweeps, without the harness runs. It is how a change to the swap model or the bill of materials can be checked cheaply; the sweeps themselves need a full run. Re-analysing the saved report reproduces the summary byte for byte (the rewritten report.json may differ in a float's last bit, from JSON parsing).
- **Run time.** About 70 minutes on 16 threads on a loaded laptop: each kernel harness runs once per K and host path, and five more times for the ablations.
- **Output.** `D/report.json` and `D/summary.md`.
