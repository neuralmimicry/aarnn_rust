---
name: single-neuron-simulation
description: Run current-clamp protocols on a single AARNN neuron (IV curve, F-I curve, rheobase, ramps, noise, sine sweeps) and report its electrical behaviour. Use when the person asks how a cell type responds to current or wants to characterise a neuron model.
license: MIT
---

# Single-neuron simulation

The `single_cell` template builds one neuron with the requested firing class
(`variant`): `RS` regular spiking, `IB` intrinsically bursting, `CH`
chattering, `FS` fast spiking, `LTS` low-threshold spiking, `RZ` resonator,
`TC` thalamocortical. For a specific reconstructed cell, import it first
(import-network) and target it with an `ids` or `property` neuron set.

## Steps

1. Pick the protocol from `library_list` with `section: "protocols"` (see
   `references/protocols.md` for when to use which).
2. Build the spec: one `population` neuron set on `hidden`, a timestamp for the
   step onset, the stimulus, a `voltage` recording at 0.1 to 0.5 ms for
   subthreshold work or `spikes` for rates, and the matching analysis.
3. Scan amplitudes with a list (`amplitude_na: [-0.2, -0.1, 0.1, 0.2]`). Prefer
   relative currents (`percentage_of_rheobase`) when comparing cell types: the
   server works out each cell's rheobase.
4. Validate, estimate, confirm, submit and poll as in plan-experiment. Single
   cells are cheap; say so, but still show the estimate.
5. Report: resting potential, input resistance from the IV slope (mV per nA
   is MΩ), rheobase, F-I slope, adaptation from ISI statistics. Use the
   analyses' numbers.

## Things to watch

- Membrane capacitance defaults to 100 pF; set
  `initialise.membrane_capacitance_pf` if the person gives a value.
- Hyperpolarising steps below about −0.3 nA push the membrane far from rest;
  keep them modest unless asked.
- Leave a baseline before the step (≥ 200 ms) so responses can be compared.
