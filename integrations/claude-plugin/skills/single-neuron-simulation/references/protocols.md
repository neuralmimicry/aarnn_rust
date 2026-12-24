# Current-clamp protocols

| Protocol | Stimulus | Measure | Use it for |
| --- | --- | --- | --- |
| IV | `constant_current`, negative to small positive steps | `scan_curve`, `steady_state_voltage` | input resistance, rectification |
| IDRest | `relative_constant_current`, 100 to 300 % of rheobase | `scan_curve`, `mean_rate`; `isi_statistics` | F-I curve, adaptation |
| IDThreshold | `relative_constant_current`, 90 to 130 % in small steps | `spike_count` | rheobase |
| APWaveform | short strong `constant_current` | `voltage` at 0.05 to 0.1 ms | spike shape |
| Ramp | `linear_current` or `relative_linear_current` | first spike time | threshold under slow depolarisation |
| SineSpec | `sinusoidal_current` scanned over `frequency_hz` | `voltage` amplitude | resonance |
| Noise | `noise_current` or `relative_noise_current` | `spikes`, `isi_statistics` | reliability, irregular firing |
| PoissonDrive | `poisson_spikes` on inputs | `population_rate`, `psth` | synaptic drive |
| SynchronousVolley | `synchronous_spikes` | `psth` | response to coincident input |
| NeuromodulatorPulse | `neuromodulator_pulse` | `neuromodulator_summary` | dopamine, serotonin, acetylcholine, noradrenaline effects |

The server's `protocols` section has a ready stimulus block for each.
