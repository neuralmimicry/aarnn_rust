---
name: circuit-simulation
description: Stimulate and record from AARNN networks (templates, the person's own networks and imported connectomes), including lesions, receptor blocks, silencing and neuromodulator pulses. Use for questions about how a circuit responds, which neurons are recruited, or what a manipulation changes.
license: MIT
---

# Circuit simulation

## Design

- **Who to drive.** Name neuron sets by meaning: a `property` set on
  `modality`, `cell_type` or `region`, a `predefined` node set from an import,
  or a `population` (`sensory`, `hidden`, `output`). `network_describe` lists
  the labels and node sets the network actually has; use those spellings.
- **What to drive with.** Spikes (`poisson_spikes`, `regular_spikes`,
  `synchronous_spikes`, `spike_replay`) for synaptic input; `sensory_drive`
  for the network's own sensory channels; currents for direct depolarisation;
  `neuromodulator_pulse` for dopamine, serotonin, acetylcholine or
  noradrenaline.
- **What to record.** `spikes` from the sets you care about, `population_rate`
  for overview, `voltage` or `synaptic_current` from a few neurons
  (`max_neurons` keeps results small), `neuromodulators` for levels.
- **Manipulations.** `scale_weights`, `disconnect` and `receptor_block`
  between sets; `silence` and `threshold_offset` on sets. Each has a start
  time, so one run can hold a baseline and a manipulated period.
- **Controls.** Give every effect a baseline window or a control run (scan a
  manipulation factor over `[1.0, 0.0]`). Use several `random_seed`s when
  differences are small.

## Run

Validate, estimate, confirm, submit and poll as in plan-experiment. Large
networks cost more per simulated second; shorten durations or record fewer
neurons before cutting runs that carry the comparison.

## Report

`response_comparison` gives the change between baseline and response windows;
`psth` gives timing around an event; `firing_rates` per set. State effect
sizes with their spread across runs. Say which labels you relied on.

## Limits

- Runs use private copies; nothing you do changes the person's stored network
  or the shared brain.
- Growth and neuromodulation continue during runs, as in the animal.
