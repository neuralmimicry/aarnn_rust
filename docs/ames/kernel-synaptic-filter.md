# Synaptic-filter kernel on the AN231E04

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this kernel. The device numbers come from the AMES resource model and the switched-capacitor simulator in `crates/aarnn-ames/src/kernel_synaptic_filter.rs`. Two inputs are measured on a Pi.Ka (crowpi2): the host write latency (25 µs, from `pika serve`), and one `FilterBilinear` low-pass section on its own (tau 5 ms to 1.02 s on CAB clocks of 51.3 kHz down to 250 Hz, mean error 0.32 %, 7 Dec 2026). Everything else marked ASSUMED below is an assumption, not a measurement. This is not a provenance record: those are logged only for circuits validated on hardware.

## Question

Can the AN231E04 compute the engine's AMPA/NMDA/GABA synaptic filter, `aarnn::dynamics::apply_synaptic_filter`, closely enough to pass the biological verdict on held-out inputs? If so, which circuit should we use, and what does it cost?

## The kernel

The engine applies the filter once per postsynaptic neuron per step, after summing all synapses onto that neuron. So one filter instance serves a neuron, not a synapse. With net drive `x` split into `exc = max(x, 0)` and `inh = max(-x, 0)`:

```text
ampa <- ampa * d_A + exc * (1 - r)
nmda <- nmda * d_N + exc * r * sigmoid(0.04 * (V + 40))
gaba <- gaba * d_G + inh
I     = (ampa + nmda - gaba) * synaptic_gain * neuromod_gain
```

- Each decay factor is `d = exp(-dt / tau)`, with tau = 5, 100 and 10 ms for AMPA, NMDA and GABA.
- The NMDA fraction is r = 0.25.
- The step is dt = 1 ms.

The reference is the engine function itself, called through `SynapticDriveParams::from_bio` and `precalculate_decays`. It is not a copy.

## Circuit

| Part | What it does |
|---|---|
| Receptor sections | Three `FilterBilinear` sections, one per receptor: `y <- p*y + g*(u + u_prev)/2`, with `p = Cint/(Cint+Cout)` and `g = Cin/(Cint+Cout)`. |
| Host | Holds the membrane potential. Each step it splits the drive, evaluates the NMDA gate and writes three analogue inputs. |
| Sum, host-sum variant | The host reads the three branch outputs and sums them digitally. |
| Sum, analogue-sum variant | A SumInv stage weights and sums the branches, and the host reads one output. |
| Clocks | Step-locked: branch *b* runs *M_b* CAB clocks per engine step, and its codes realise the per-clock pole `d_b^(1/M_b)`. |

The gate stays on the host. The "ungated" class has the NMDA deposit ignore the membrane potential, and it fails both verdicts: charge error 224 %, gate error 1.16.

## Findings

### 1. Clock planning decides whether the kernel fits at all

The codes allow `Cout >= 1` and `Cint <= 255`, so the pole of one clock must satisfy `1 - p >= 1/256`. A section that runs M clocks per engine step therefore needs `tau·M <= 256` steps. At NMDA's 100 ms, that is at most 2.5 clocks per step. This rules out the obvious designs:

- **One fast clock (1 MHz).** All three poles clamp. The design fails both verdicts, with a charge error of 96 %.
- **One shared 2.5 kHz clock.** It realises the poles, but 2.5 clocks per step is not a whole number. A held input is therefore sampled two or three times depending on the step. It passes the functional verdict but fails the biological one on all eight device instances (charge error 21 %).

Separate clocks per branch, each a whole multiple of the step, remove the problem. The recommended design runs AMPA at 16 kHz, NMDA at 1 kHz and GABA at 8 kHz.

### 2. Host writes must be phase-locked to the CAB clock

The host holds each input for one step, and the section samples it M times. If the host's writes are not locked to the CAB clock, a tick can land within the host's timing jitter of a write. That event is then sampled M − 1 or M + 1 times. At M = 2, this puts the event's deposit off by about half.

- **Regression test** (`phase_locked_host_writes_remove_the_nmda_hold_error`):
  - without phase lock, 9 of 64 device seeds hit this, and their worst event is 51 % off;
  - with writes locked to the CAB clock, every seed stays within 0.22 %.
- **Effect in the full run:** the unlocked 16-bit host-sum design fails the gate check on 2 of 8 instances (gate error 0.35). The locked 16-bit design passes all 8.

Phase locking is ASSUMED to be possible: the host's step tick would have to be derived from the chip's clock, or the reverse. Neither is built or measured on the Pi.Ka yet.

### 3. ADC resolution sets the remaining floor

The readout is scaled for a fully open gate. When the gate is mostly closed (sigmoid = 0.20 at −75 mV), one event's NMDA response peaks at about 15 LSB of a 12-bit converter. Rounding the decaying tail then loses a few percent of its charge and bends the fitted time constant. With phase-locked writes:

| Converters | Biological verdict (instances passing) |
|---|---|
| 12-bit host-sum | 6/8 (NMDA tau up to 11 %) |
| 12-bit analogue-sum | 7/8 (one instance at 6.1 % charge error) |
| 14-bit | 8/8 |
| 16-bit | 8/8 |
| 12-bit input DACs, 16-bit ADC | 8/8 |

So the ADC sets the floor, and the input DACs can stay at 12 bits.

### 4. Slow kernels need a decimated clock

The GA samples NMDA tau from 10 to 300 ms (`src/ga.rs`). At 300 ms even one clock per step breaks the pole limit, since `tau·M = 300 > 256`. Clocks below the step rate fix this.

- **Circuit.** The branch clock runs once every K engine steps, so M = 1/K.
- **Host writes.** The host sums the drive over each block of K steps and writes the block sum at the block's end. The tick follows half a step later, so the write is phase-locked by construction. Without phase lock, a decimated branch is rejected as a violation.
- **Pole per update.** It is `d^K`, so the limit becomes `tau <= 256·K` steps.
- **Floor.** The slowest CAB clock at which the section was measured to hold on the Pi.Ka is 250 Hz, which gives K ≤ 4 at dt = 1 ms. A single `FilterBilinear` section can therefore realise tau up to about 1 s, which matches the 1.02 s measured at that clock.

That covers the GA's ranges for:

- NMDA (up to 300 ms);
- dendritic calcium (up to 400 ms);
- the adaptive threshold (up to 1 s).

It does not cover the dendritic plateau (up to 1.2 s), STP recovery (up to 5 s) or homeostasis (up to 10 s). Those need a cascade or a different layout.

The tuner picks the decimation itself. At the default NMDA tau of 100 ms, the 12-bit analogue-sum design chose a 333 Hz NMDA clock (K = 3).

- **Regression test** (`a_decimated_branch_realises_a_slow_nmda_kernel`), with NMDA tau = 300 ms:
  - one clock per step clamps the pole;
  - an unlocked K = 2 branch is rejected;
  - a locked K = 2 branch realises the kernel within 2 % in charge and tau.

### 5. Slow kernels need a 16-bit ADC

A slower kernel integrates a sustained train to a larger state, which sets the readout's full scale. A single event's peak does not grow with it. So each event uses fewer LSB as tau grows, and the readout floor from finding 3 gets worse.

| Converters (phase-locked) | AMPA/NMDA/GABA tau 5/100/10 ms | 5/300/10 ms | 50/300/50 ms |
|---|---|---|---|
| 12-bit host-sum | 6/8 | 0/8 (charge 20 %) | 1/8 |
| 12-bit analogue-sum | 7/8 | 2/8 (charge 34 %) | 3/8 |
| 14-bit | 8/8 | 7/8 (charge 8.8 %) | 8/8 |
| 12-bit input DACs, 16-bit ADC | 8/8 | 7/8 (charge 7.1 %) | 8/8 |
| 16-bit host-sum | 8/8 (charge 1.3 %) | **8/8** (charge 2.5 %) | **8/8** (charge 1.0 %) |
| 16-bit analogue-sum | 8/8 (charge 1.4 %) | **8/8** (charge 3.6 %) | **8/8** (charge 1.9 %) |
| 16-bit host-sum, not locked | 6/8 | 4/8 | 4/8 |

For a network whose NMDA tau sits near the top of the GA range, use a 16-bit ADC and a decimated NMDA clock with phase-locked writes. Every passing design at 300 ms decimates NMDA, at K = 2, 3 or 4.

### 6. Tune for the biological verdict, on training instances only

The first tuner minimised the functional branch error. Once the sampling rule allowed one clock per step for synced designs, it preferred that clock even where it did worse on the held-out biological checks. A refinement stage now runs after it:

- **Search.** Coordinate descent over each branch's clocks per step (from 1/4 to 64) and over the input headroom.
- **Score.** The worst ratio of any metric to its threshold, including NRMSE, so 1.0 is the pass line.
- **Data.** The training suite, scored over 8 device instances drawn from the training seed namespace. These never overlap the held-out instances.

With 3 tuning instances, the refinement overfitted and some classes got worse on held-out. With 8, every class is equal to or better than before.

## Results

Held-out verdicts over 8 device instances, with the measured Pi.Ka host path and the default tau (5/100/10 ms). The full tables, the codes for every class and the assumptions are in:

- [results/synaptic-filter-2026-12-09/summary.md](results/synaptic-filter-2026-12-09/summary.md) (default tau);
- [summary-tau-5-300-10.md](results/synaptic-filter-2026-12-09/summary-tau-5-300-10.md) (slow NMDA);
- [summary-tau-50-300-50.md](results/synaptic-filter-2026-12-09/summary-tau-50-300-50.md) (all slow).

| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Gate | tau max |
|---|---|---|---|---|---|---|---|
| step-locked/host-sum/16-bit/synced | 16000 / 1000 / 8000 | 8/8 | **8/8** | 0.82 % | 1.31 % | 0.010 | 1.03 % |
| step-locked/analogue-sum/14-bit/synced | 16000 / 1000 / 8000 | 8/8 | **8/8** | 0.82 % | 1.12 % | 0.010 | n/a |
| step-locked/analogue-sum/12-16-bit/synced | 16000 / 1000 / 8000 | 8/8 | **8/8** | 0.82 % | 1.37 % | 0.009 | n/a |
| step-locked/analogue-sum/16-bit/synced | 16000 / 1000 / 8000 | 8/8 | **8/8** | 0.82 % | 1.38 % | 0.009 | n/a |
| step-locked/analogue-sum/12-bit/synced | 32000 / 333 / 8000 | 8/8 | 7/8 | 1.38 % | 6.05 % | 0.019 | n/a |
| step-locked/host-sum/12-bit/synced | 2000 / 2000 / 8000 | 8/8 | 6/8 | 1.09 % | 5.21 % | 0.022 | 11.17 % |
| step-locked/host-sum/16-bit (not locked) | 32000 / 2000 / 16000 | 8/8 | 6/8 | 1.65 % | 3.36 % | 0.354 | 2.87 % |
| step-locked/analogue-sum/12-bit (not locked) | 32000 / 2000 / 16000 | 8/8 | 6/8 | 1.65 % | 4.54 % | 0.363 | n/a |
| step-locked/host-sum/12-bit (not locked) | 16000 / 2000 / 16000 | 8/8 | 5/8 | 1.44 % | 6.75 % | 0.024 | 10.41 % |
| step-locked/host-sum/8-10-bit (chip LUT input) | 2000 / 2000 / 16000 | 8/8 | 0/8 | 3.08 % | 25.0 % | 0.183 | 141 % |
| shared-clock/host-sum/12-bit | 2500 / 2500 / 2500 | 8/8 | 0/8 | 2.61 % | 21.2 % | 0.198 | 11.3 % |
| fast-clock/host-sum/12-bit | 1 MHz, all three | 0/8 | 0/8 | 31.3 % | 96.3 % | 0.910 | inf |
| step-locked/ungated/12-bit | 32000 / 2000 / 8000 | 0/8 | 0/8 | 47.5 % | 223 % | 1.160 | 1.90 % |

Clocks are AMPA / NMDA / GABA. The thresholds are those of the run:

- functional: NRMSE ≤ 5 %;
- biological: charge, shape, summation and tau errors ≤ 5 %, and gate error ≤ 0.05 of the open-gate NMDA charge.

Tau is reported only where the branches are read separately (host-sum).

## Recommended circuit (SIMULATED)

For the default tau, the recommended design is `step-locked/analogue-sum/12-16-bit/synced`. It uses 12-bit input DACs, one 16-bit ADC on the summed output, and host writes phase-locked to the CAB clocks.

| Branch | f_clk | SYS/CAB divider | Cin | Cint | Cout | tau realised | R_in | R_f | C_f |
|---|---|---|---|---|---|---|---|---|---|
| AMPA | 16 kHz | 2/500 | 6 | 159 | 2 | 5.000 ms | 10.4 MΩ | 31.2 MΩ | 159 pF |
| NMDA | 1 kHz | 32/500 | 13 | 199 | 2 | 100.0 ms | 76.9 MΩ | 500 MΩ | 199 pF |
| GABA | 8 kHz | 4/500 | 14 | 159 | 2 | 10.00 ms | 8.93 MΩ | 62.5 MΩ | 159 pF |

**Continuous-time equivalent.** Each branch becomes an inverting lossy integrator: R_in to the summing node, with R_f in parallel with C_f in feedback, so tau = R_f·C_f. The equivalent resistance is `R = 1/(f·C)` with an ASSUMED 1 pF unit capacitor. On a PCB, scale the impedances: for example, NMDA with R_f = 1 MΩ and C_f = 100 nF.

**Summing stage.** The SumInv weights are realised as 0.2661, 0.7456 and −0.2830, against targets of 0.2660, 0.7456 and −0.2830.

**Slow NMDA (300 ms).** Use the 16-bit analogue-sum design from the slow-NMDA run. Its NMDA branch runs at 333 Hz (K = 3, SYS/CAB 128/375) with codes Cin 15, Cint 199, Cout 2, and realises 300.0 ms. AMPA runs at 1 kHz (codes 88/140/31) and GABA at 16 kHz (7/160/1).

**Resources:**

- four op-amps: three sections and the SumInv;
- three analogue inputs and one analogue output;
- three host writes and one host read per step, with one step of pipeline latency.

**Packing.** This gives one instance per chip, limited by the seven analogue I/O cells and not by the CABs. At one neuron per chip, this is a fidelity reference, not a way to scale. Keeping the filter output on the chip, feeding a neuron circuit in the same device, would free the readout cell. That is the next layout to evaluate.

**Layouts no public design has exercised:**

- the SumInv stage;
- three host analogue inputs;
- an analogue readout to the host, which the Pi.Ka does not have.

## Axonal transmission stays digital

The engine's axonal transmission is a whole-step delay plus a constant attenuation per synapse (`compute_delay_and_attenuation`). This was analysed, not simulated:

- **Delay.** An analogue delay on the AN231E04 needs a relay node per CAB, which comes to about four axons per chip. An event queue in the FPGA or host is exact and costs a few bits of RAM per spike in flight.
- **Attenuation.** It is a constant gain, so it folds into the synaptic weight before the filter.

Nothing in transmission should go on the FPAA. Delay belongs in the digital event path.

## Open items

- **Hardware validation.** It needs three things:
  - an ADC path to the host, since the Pi.Ka has none;
  - three host analogue inputs;
  - a step tick phase-locked to the chip clock.
- **Proposal, not adopted: the tau metric at 12 bits.** At 12 bits, the tau check partly measures the readout floor on the −75 mV probe. Fitting tau on the largest-amplitude probe would separate the circuit from the converter. Metric changes go to the project owner first, so the metric is unchanged here.
- **Co-location.** Evaluate the filter on the same chip as a neuron circuit, to recover I/O cells.
- **Kernels slower than 1 s.** The plateau, STP recovery and homeostasis time constants exceed what one decimated section can hold at a 250 Hz floor. Cascaded sections or a slower measured clock would be needed.

## Reproduce

```bash
cargo run --release -p aarnn-ames --bin ames -- --device pika-measured \
    kernel synaptic-filter --out D
```

The run is deterministic from `--seed` (default 1) and takes a few minutes on 8 threads, most of it in the refinement stage. It writes `D/report.json` and `D/summary.md`. To run other time constants, add `--tau-ms AMPA,NMDA,GABA`, for example `--tau-ms 5,300,10`.
