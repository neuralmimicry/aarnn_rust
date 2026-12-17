---
name: explore-morphology
description: Look at the shapes and metrics of neurons in an AARNN network (dendrite and axon lengths, branch counts, topology class) and explain them. Use when the person asks what a neuron looks like, how cells differ, or wants to pick neurons by morphology for an experiment.
license: MIT
---

# Explore neuron morphology

AARNN neurons are built from compartments (soma, axon hillock, axon and
branches, boutons, synaptic gaps, dendrites and branches), and grow and prune
during development. Their topology follows the species: insect neurons are
mostly unipolar, with the soma off the signalling path and the spike
initiation zone on the neurite; mammalian cortical neurons are multipolar.

## Steps

1. Identify the network (`networks_list`, `network_describe`).
2. Call `morphology_get` with the `network`, a `population` (`sensory`,
   `hidden` or `output`) and a few `ids`. Start with `metrics_only: true`:
   total dendritic and axonal length, branch counts, depth, topology class.
3. Summarise in words and, where it helps, a small table. Compare like with
   like (same population or cell type).
4. To pick neurons for an experiment by morphology, prefer a
   `topology_class` or `property` neuron set over hand-picked ids; it stays
   correct when the network grows.

## Notes

- Morphology changes as networks develop. Say when the data was taken (the
  network's current state) and that growth continues during runs.
- If `morphology_get` is not available on this server, `network_describe`
  still gives labels and sizes.
- Do not infer function from shape alone; suggest an experiment
  (single-neuron-simulation) to test it.
