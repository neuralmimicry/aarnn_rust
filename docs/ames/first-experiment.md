# AMES first experiment (spec section 8)

> **Hardware status: SIMULATED.** No FPAA was programmed or measured. Every AN231E04 number below comes from the AMES resource model and switched-capacitor simulator. Its device figures are cited in [gap-assessment.md](gap-assessment.md), and those not documented by the vendor are marked ASSUMED there. The only measured quantity is the CPU time of the digital AARNN variant on the development laptop.

## Question

How many biologically faithful AARNN compartments, neurons or microcircuits can one AN231E04 represent, at what energy and timing accuracy? And which mix of analogue circuit, digital logic and software reaches the required fidelity most cheaply?

## Structure under test

The built-in canonical neuron, `ames reference` (`biological_reference::canonical`):

- **Soma:** engine Izhikevich RS preset (a 0.02, b 0.2, c -65 mV, d 8), with AARNN adaptive threshold (tau 200 ms, increment 0.5) and 2 ms refractoriness. Source: the engine's `apply_aarnn_human_biomimicry_defaults` preset.
- **Dendrites:** 2 basal and 2 apical branches with 3 compartments each, 12 in total.
  - Compartment length is the network's trunk scale (basal 0.75, apical 1.35).
  - Membrane tau is 20 ms, a literature default.
  - Axial coupling comes from `aarnn_distance_attenuation_per_unit` 0.15.
  - Forward and back-propagation gains are the preset values (basal 1.10 / 0.95, apical 0.85 / 1.25).
- **Synapses:**
  - 24 excitatory synapses, 2 per compartment, weight 24.
  - 6 inhibitory synapses, one per trunk plus two perisomatic, weight 14.
  - Kinetics: AMPA 5 ms, NMDA 100 ms (ratio 0.25, voltage gate slope 0.04 at the local compartment), GABA 10 ms.
  - Each synapse is scaled by its driving force, using AARNN reversal potentials (0 and -80 mV).
  - Delays are 0.6-3.5 ms, from the engine transport model with procedural axon lengths.
- **Active dendrites:** the AARNN calcium/plateau kernel (calcium tau 120 ms, plateau tau 350 ms) on every compartment.

The dendritic layout, the synapse placement and the weights are procedural. The provenance map in the reference records this; no measured morphology is used.

## Implementations

All four variants receive the same stimuli. The ground truth is the reference model integrated at 0.05 ms.

| Variant | What it is |
|---|---|
| (a) | The fully digital AARNN neuron at the engine's production step (1 ms, 0.5 ms Izhikevich sub-steps, arrivals on the 1 ms grid). |
| (b) | An all-analogue FPAA membrane plus dendritic circuit, running in real time. Every compartment, receptor trace, NMDA gate (LUT), driving force (multiplier), active-dendrite stage, the Izhikevich soma (multiplier squarer), recovery and threshold adaptation are analogue CAMs. Events are pulses from the host. Op-amp auto-null is on. |
| (c) | A hybrid FPAA/FPGA design. Analogue compartments and soma. Synaptic traces, NMDA gating, driving force, active dendrite and threshold adaptation run on an FPGA (24-bit state, 20 us update) through 12-bit converters. Events are scheduled by the FPGA. |
| (d-bio) | A reduced circuit found by the optimisation engine under the **biological-fidelity** constraint and a 4-chip budget (one Pi.Ka board). |
| (d-func) | A reduced circuit found under the **functional-equivalence** constraint and the same budget. |

Both searches are seeded with:

- (b) and (c);
- a hand-written reduced start point;
- the GNAT candidates, each applied to (b) and to (c).

They optimise five objectives on the training split only, and use a different simulated device instance (mismatch seed) from the one used for the held-out verdicts.

## Stimuli

Train and held-out stimuli come from disjoint seed namespaces and differ in kind. The optimiser never sees the held-out split.

| Protocol | Train | Held-out |
|---|---|---|
| Synaptic drive (2 s) | Poisson, rates (8, 12), (14, 20) and (5, 8) Hz for E and I | Rate-modulated at 4 Hz with depth 0.8; correlated (c = 0.25); Poisson (11, 16) Hz |
| Somatic current steps (600 ms) | 5, 8, 14, 22 | 6.5, 11, 18, 26 |
| Dendritic integration (k inputs on the distal compartment, synchronous and asynchronous) | First basal branch, k = 1, 2, 4, 6 | First apical branch, k = 1, 2, 4, 6 |
| Perturbation (1 ms pulse during tonic firing) | Tonic 9, phases 0.2, 0.5, 0.8 | Tonic 12, phases 0.35, 0.65, 0.9 |

## Acceptance thresholds (held-out)

| Verdict | Requirement |
|---|---|
| Biological fidelity | Every condition below holds |
| | Minimum coincidence factor Gamma >= 0.80 (+-2 ms) |
| | van Rossum distance squared per reference spike <= 0.30 (tau 10 ms) |
| | Spike-count error <= 10 % |
| | Soma RMSE <= 2 mV, with spikes excised |
| | Dendrite RMSE <= 2 mV |
| | Adaptation-index error <= 0.05 |
| | F-I error <= 10 % |
| | Dendritic-integration error <= 15 % |
| | Perturbation-response error <= 0.10 |
| Functional equivalence | Minimum Gamma >= 0.60 and spike-count error <= 20 % on synaptic drive only. This says nothing about membranes, dendrites or adaptation. |

RESULTS_PLACEHOLDER
