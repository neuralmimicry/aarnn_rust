# Requests and how they map to specs

The server's own gallery is `library_list` with `section: "examples"`; each
entry has the request, notes and a spec that validates. These notes explain
the choices so you can adapt them.

- **"Drive the fly's sugar neurons at 50 and 150 Hz and see if MN9 fires."**
  Two neuron sets by label (`modality: sugar`, `cell_type: MN9`), a Poisson
  stimulus with `rate_hz: [50, 150]` (a two-run scan), spikes from both sets,
  and a `response_comparison` of MN9 before and during the drive. Needs a fly
  network carrying those labels (a connectome import).
- **"IV curve of a L5 pyramidal cell."** Single-cell template, a
  `constant_current` with four amplitudes, voltage recorded at 0.5 ms, and a
  `scan_curve` of the steady-state voltage late in the step. For a
  morphology-specific answer, import a SONATA L5 cell first.
- **"F-I curve from rheobase to three times rheobase."**
  `relative_constant_current` with `percentage_of_rheobase` 100 to 300, so the
  steps follow the cell's own threshold; `scan_curve` with `mean_rate`.
- **"Grow a C. elegans network for 10 minutes then test chemotaxis in
  MuJoCo."** `development_ms: 600000` before the protocol, an embodiment on
  the `chemotaxis_plate` world, and `chemotaxis_index` as a metric. Three seeds
  to see the spread.
- **"Put the MaleCNS VNC in the MuJoCo fly and measure walking."** Import
  first (import-network skill), then an `imported` network with the
  `drosophila_banc` body on `flat_ground` and walking metrics.
- **"Run the hexapod CPG on the real robot in stand mode."** The
  `real_hexapod` engine; physical, so it needs a person's approval token in
  addition to the estimate confirmation.
