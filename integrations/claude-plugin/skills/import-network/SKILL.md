---
name: import-network
description: Bring a published circuit into AARNN as the person's own network, from a SONATA circuit (for example a cortical microcircuit or a connectome export). Use when the person wants to simulate a specific circuit, a named connectome or a region of one, rather than a built-in template.
license: MIT
---

# Import a network

Imports turn a circuit description into an AARNN network that belongs to the
person's account. The import keeps the biology: cell positions, morphology
classes, synapse counts and signs, and the species' neuron topology
(multipolar mammalian neurons; unipolar insect neurons whose soma sits off the
signalling path). Experiments then refer to it as
`{"kind": "imported", "import_id": "..."}`.

## Steps

1. **Inspect first (free).** `network_inspect_sonata` with
   `request: {"config_path": "<path>"}`. Paths are relative to the server's
   import root; the server refuses anything outside it. The answer lists
   populations, node sets and sizes without reading the data. Show the person
   the populations and node sets and ask which part they want.
2. **Choose the extract.** Large circuits rarely need importing whole. Narrow
   with any of:
   - `node_set`: a named node set from the circuit;
   - `populations`: a list of population names;
   - `sphere`: `[x, y, z, radius]` in the circuit's micrometres;
   - `max_cells`: an upper bound;
   - `species`: `drosophila`, `mouse`, `rat`, `human`, `celegans`, ... (sets
     the topology rules when the circuit does not say);
   - `fidelity`: how much morphological detail to keep;
   - `morphologies`, `virtual_inputs`, `outputs`, `synapse_weight`,
     `max_hidden`: see the importer's report for what each did.
3. **Confirm and start.** Imports use compute and storage. Tell the person
   the extract (cells, populations) and get a yes. Then call
   `network_import_sonata` with the same `request`, `confirmed: true` and an
   `idempotency_key`.
4. **Follow it.** `network_import_status` with the returned `import_id` until
   it reports done. Large imports take minutes; keep the conversation going
   and check back.
5. **Describe the result.** `network_describe` with
   `{"kind": "imported", "import_id": ...}`. Report sizes, labels and node
   sets. Point out anything the importer reported as dropped or approximated.

## Notes

- If the tools say import is not available on this server, the server was
  built without the importer or has no import root configured. Say so; do
  not try to work around it.
- Never ask the person to upload files through the chat. Circuits are read
  from the server's import root, which its operator manages.
- Connectome-scale extracts (for example a fly ventral nerve cord) need a
  matching body to drive in a simulator; see embodied-experiments.
