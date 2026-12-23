# AMES: precision of the all-analogue neuron, and per-instance calibration

> **Hardware status: SIMULATED.** No FPAA was programmed or measured for this work. Every number comes from the AMES switched-capacitor simulator on the measured Pi.Ka device profile (`--device pika-measured`), the canonical 12-compartment reference, and the `budget full` stimulus suites. Its 0.1 % capacitor-ratio mismatch, 250 uV auto-nulled offsets and 300 nV/rtHz noise are the datasheet figures cited in [gap-assessment.md](gap-assessment.md).

The all-analogue neuron (variant b) keeps the full structure. It fails the biological verdict by 1.2-1.4x on held-out stimuli (first experiment), and its score swings widely between simulated device instances. This note asks where that loss comes from, which circuit changes recover it, and whether a calibration step recovers what the circuit cannot.

The bio and func numbers are the worst normalised error over the acceptance metrics; 1.0 is the limit. Unless stated otherwise, the genome is `b` with a 20 mV/V membrane scale. **Seed** sets the stimulus suite and the simulated device instance (mismatch, offsets, noise). Tuning used the training split only, and held-out results are marked as such. Section 1 and the in-sample oracle of section 4 were measured while the fitted driving-force scale of section 3 was still in place. The final held-out table of section 4 is without it.

## 1. Where the quantisation loss is

The per-class switches (`ames evaluate --disable <class>`) split the quantisation loss. With mismatch, offsets and noise off, over training seeds 1-4:

| Disabled | bio (median) |
|---|---|
| nothing | 1.78 |
| `sar-products` (the SAR of every analogue multiplier) | 0.98 |
| `sar-dendrite` (only the active-dendrite gain products) | 1.13 |

Most of the products' SAR loss sits in one place: the active dendrite's gain product, `ADprod = ADgain x ADmix`.

The AN231E04 multiplier digitises one operand with its 8-bit SAR. The generator gave the SAR the mixed dendritic current. That signal is small near threshold and coded on a current scale sized for the largest synaptic burst. The other operand, the plateau gain, is bounded in [0, 2] on 1 unit per volt.

**Circuit change: the SAR digitises the gain, not the current** (`circuit_generator.rs`, operand order of `ADprod`). It costs nothing in hardware. Training split, 8 seeds:

| | deterministic (no mismatch, offsets, noise): mean / median | all non-idealities: mean / median |
|---|---|---|
| before | 1.80 / 1.38 | 2.45 / 2.65 |
| after | **1.07 / 1.10** | 2.29 / 2.35 |

With deterministic hardware this recovers essentially all of the active-dendrite SAR loss. With every non-ideality on, the gain is small because mismatch then dominates. Disabling mismatch alone takes the mean from 2.29 to 1.35; disabling offsets or noise changes little.

## 2. A simulator correction: self-feedback and constants are capacitor ratios too

Until now the simulator realised an integrator's self-feedback and every block's constant input exactly, with no ratio quantisation and no mismatch. On the chip both are capacitor ratios: a constant is a reference voltage through one. The expanded Izhikevich soma, `dv/dt = 0.04 v^2 + 5 v + 140 + I - u`, relies on both, so the old simulator flattered it.

Now each self-feedback gain is realised as an 8-bit ratio with mismatch, and each constant input is mismatched. The 8-bit level of a constant is not modelled, because the reference itself is programmable. These draws come from their own random stream, so every other coefficient of a device instance is unchanged. `ESTIMATOR_REVISION` covers simulator changes, so old search checkpoints are not resumed.

## 3. Negative results

- **The Izhikevich soma in vertex form.** `0.04 v^2 + 5 v + 140` is the same polynomial as `0.04 (v + 62.5)^2 - 16.25`. The vertex form avoids cancelling terms of about 170, 325 and 140 near rest, so in principle mismatch should move the rheobase less. It was built with a level-shift summer and a multiplier squaring the shifted voltage.
  - The first build clipped the shifted voltage above about -5 mV, and the clipping alone doubled the discretisation error.
  - Unclipped, it matched the expanded form exactly with no non-idealities (bio 0.649 both).
  - With all non-idealities it was worse on both simulators: training mean 3.22 against 2.29, then 3.17 against 2.38 with the correction of section 2. It was also more excitable, with an F-I error on 5 of 8 seeds.
  - Removed.
- **Fitting the driving-force scale to the membrane range**, so the synaptic product's SAR uses its full code range. Over 16 held-out instances with calibration it gave a lower mean (1.54 against 1.64). But it gave half the biological passes (3 against 6), a worse functional error (0.58 against 0.49) and a higher median (1.46 against 1.38). The paired comparison was 9 to 6 in favour of the fixed scale. Removed; the fixed scale of 1 per volt stays.
- Earlier on this branch: raising the clock oversampling hurt, and an offset-split squarer lowered spike detection and lost fidelity. A 20 mV/V membrane scale helped (that is the genome used here).

## 4. Per-instance calibration: a soma tonic trim

Mismatch of 0.1 % moves the soma's rheobase by a fraction of a current unit. That shifts spike counts, spike timing and, through tonic-rate drift, the perturbation response. Matching a specific reference on mismatched silicon is what calibration does on real hardware: drive the neuron, count its spikes, and trim a constant current into the soma. That trim is one extra reference capacitor on the soma integrator.

`fpaa_calibration::calibrate_tonic` does this on a simulated device instance:

1. It simulates the **training** split at trims from -1 to +1 current units: a coarse grid in steps of 0.25, then a fine grid in steps of 0.05 around the best coarse point (15 evaluations).
2. Its objective is the summed spike-count error, which a board can measure from its spike output.
3. The smallest trim with the fewest count errors wins, so an instance whose counts already match is left alone.

The trim is stored as a `tonic-trim` `CalibrationParam`, which the simulator now applies. `ames evaluate --calibrate --heldout` calibrates on the training split and scores the held-out split on the same device instance.

**An in-sample oracle first.** Over training seeds 1-8, the best of nine trims per instance gave mean 1.12 against 2.38 untrimmed. That is about what removing mismatch gives (1.35). The best trims were between -0.2 and +0.2.

**The first rule was revised after one held-out failure.** The first version broke ties by spike-time error. On seed 1, whose counts already matched, that moved the trim to +0.12, and the held-out perturbation response flipped (1.37 to 2.59). The rule became count-only with the smallest trim winning ties. The revision was made after seeing held-out seeds 1-8, so seeds 9-16 are the fresh test. (That run, with the fitted driving-force scale of section 3, gave 6 better, 1 worse, 1 same on seeds 9-16.)

**Held-out results**, final configuration: operand swap, the correction of section 2, fixed driving-force scale; all non-idealities; 16 device instances.

| Seeds | Uncalibrated: mean / median / biological passes | Calibrated: mean / median / biological passes | Better / worse / same |
|---|---|---|---|
| 1-8 (used to revise the rule) | 2.41 / 1.54 / 2 | 1.72 / 1.66 / 3 | 3 / 3 / 2 |
| 9-16 (fresh) | 3.28 / 3.89 / 0 | **1.56 / 1.16 / 3** | 6 / 0 / 2 (sign test p = 0.03) |
| all 16 | 2.85 / 3.02 / 2 | **1.64 / 1.38 / 6** | 9 / 3 / 4 (p = 0.15) |

Functional error over all 16: 0.63 uncalibrated, 0.49 calibrated.

- **Calibration roughly halves the median held-out biological error and triples the passes.** Most of the gain comes from instances whose perturbation response had flipped (seed 3: 4.04 to 0.61, seed 12: 4.86 to 1.06, seed 16: 4.07 to 0.98).
- **Six of 16 calibrated instances pass the biological verdict on held-out stimuli:** seeds 1, 3, 5, 10, 14 and 16. Two passed uncalibrated (seeds 1 and 5). This is not a capacity: 10 of 16 still fail, and the design needs 38 chips (0.026 neurons per AN231E04).
- **Per instance it is noisy.** Over all 16 the paired test is not significant (p = 0.15), because the perturbation response flips either way on small changes (see section 5). Seed 2 got worse (1.14 to 1.82), and seed 5 lost margin (0.50 to 0.93) but still passes.
- **What remains** is spike coincidence (1.03-1.82x) and perturbation-response flips (up to 4.01x).

**It does not help the hybrid (c).** The same 16 instances, `--variant c` (6 chips, digital synapses, traces and slow state on the FPGA), held-out:

| | Mean bio | Biological passes | Functional passes |
|---|---|---|---|
| uncalibrated | 4.21 | 0 / 16 | **10 / 16** |
| calibrated | 2.42 | 0 / 16 | 6 / 16 |

The hybrid's trims were large (-0.95 to +0.53). Its training-split count errors do not come from a rheobase shift alone, so forcing the counts to match distorts spike timing. Calibration lowered its biological error but cost four functional passes. `--calibrate` is therefore an option, not a default, and the trim objective suits the all-analogue soma only.

**The correction of section 2 also changes the hybrid's robustness.** With it, the hybrid is functionally equivalent on 10 of 16 held-out instances. The first experiment's "4 of 5 instances" ([first-experiment.md](first-experiment.md)) used the old simulator.

**On a board,** the trim needs a way to drive the neuron with known current and to count its spikes. The Pi.Ka offers no analogue input (gap assessment, section 7), so this is simulated only.

## 5. A proposed change to the perturbation-response metric (not made)

The perturbation response is now the most fragile metric. Calibrated instances flip between passing and about 4x on it. The test pulse is placed at a fixed absolute time: 400 ms plus the phase times the **reference's** period. A candidate whose tonic rate differs by 1-2 % has drifted to a different phase of its own cycle by then. It is scored at another point of the phase-response curve than the reference, and an instance can fail on rate drift that the rate metric already passes.

A phase-matched variant would:

1. find the candidate's own phase at the pulse (time since its last spike over its own period);
2. compare its spike advance with the reference's PRC interpolated at that phase.

That tests the curve's shape, not the phase alignment. This changes a verdict definition, so it is proposed for the owner's decision and not implemented.

## Reproduce

```bash
cargo build --release -p aarnn-ames
G=genome.json   # all-analogue genome with "membrane_mv_per_volt": 20.0
for s in $(seq 1 16); do
  ./target/release/ames evaluate --budget full --variant b --genome $G --device pika-measured --seed $s --heldout
  ./target/release/ames evaluate --budget full --variant b --genome $G --device pika-measured --seed $s --heldout --calibrate
done
# attribution, training split:
./target/release/ames evaluate --budget full --variant b --genome $G --device pika-measured --seed 1 --disable mismatch,offsets,noise,sar-dendrite
```
