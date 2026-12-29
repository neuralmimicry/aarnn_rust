# Experiment spec cheat sheet (aarnn.experiment/v1)

The authoritative schema is the `experiment_schema` tool (or the
`aarnn://experiment/schema` resource). This page is a map of it.

## Top level

| Field | Meaning |
| --- | --- |
| `schema_version` | `"aarnn.experiment/v1"` (default) |
| `info` | `title` (required), `description`, `hypothesis`, `tags` |
| `scan_type` | `grid` (default: every combination) or `coupled` (lists zipped, same length) |
| `initialise` | the network and run settings |
| `neuron_sets` | named groups of neurons |
| `timestamps` | named onset times |
| `stimuli` | named inputs, each targeting a neuron set at timestamps |
| `recordings` | named measurements |
| `synaptic_manipulations`, `neuronal_manipulations` | lesions, blocks, scaling, silencing |
| `embodiment` | optional body in a simulator or on the real hexapod |
| `analyses` | named analyses over recordings |

Names are `[a-z0-9_]`, start with a letter, at most 64 characters, and refer
to each other by name (a stimulus's `delivery.targeted` names a neuron set).

## Units

Times in ms, currents in nA, voltages in mV, rates and frequencies in Hz,
capacitance in pF, positions in m, angles in degrees.

## initialise

- `network`: `{"kind": "template", "template": "single_cell", "variant": "RS"}`,
  `{"kind": "workspace", "workspace_id": "..."}` or
  `{"kind": "imported", "import_id": "..."}`.
- `duration_ms` (required), `development_ms` (growth before the protocol,
  default 0), `random_seed`, `dt_ms` (defaults to the network's),
  `v_init_mv`, `membrane_capacitance_pf`.
- `fidelity`: `aarnn_depth` (defaults to the network's) and
  `numerical_profile` (`reference`, or `gpu_where_certified`).
- `neuromodulators`: starting `dopamine`, `acetylcholine`, `serotonin`,
  `noradrenaline` levels.

## neuron_sets (`type`)

`all`, `population` (`sensory` | `hidden` | `output`, optional `layer`),
`ids` (indices within a population), `property` (`cell_type` | `region` |
`modality` with `values`), `topology_class` (`multipolar`, `unipolar`,
`pseudo_unipolar`, `bipolar`, `anaxonal`), `predefined` (an imported node
set), `combined` (`union` | `intersection` | `difference` of other sets).
Most accept `sampling: {"sample_percentage": 10, "sample_seed": 1}`.

## timestamps (`type`)

`single` (`start_time_ms`), `regular` (`start_time_ms`, `interval_ms`,
`number_of_repetitions`), `explicit` (`times_ms`).

## stimuli (`type`)

Each has `delivery: {targeted, timestamps, timestamp_offset_ms, duration_ms}`
except `neuromodulator_pulse`.

| Type | Parameters |
| --- | --- |
| `constant_current` | `amplitude_na` |
| `linear_current` | `start_amplitude_na`, `end_amplitude_na` |
| `pulse_current` | `amplitude_na`, `width_ms`, `frequency_hz` |
| `sinusoidal_current` | `amplitude_na`, `frequency_hz`, `offset_na`, `phase_deg` |
| `noise_current` | `mean_na`, `sd_na`, `tau_ms` |
| `relative_constant_current` | `percentage_of_rheobase` |
| `relative_linear_current` | `start_percentage_of_rheobase`, `end_percentage_of_rheobase` |
| `relative_noise_current` | `mean_percentage_of_rheobase`, `sd_percentage_of_rheobase` |
| `poisson_spikes` | `rate_hz` |
| `sinusoidal_poisson_spikes` | `minimum_rate_hz`, `maximum_rate_hz`, `modulation_frequency_hz` |
| `regular_spikes` | `frequency_hz` |
| `synchronous_spikes` | one volley per timestamp |
| `spike_replay` | `spikes: [{neuron, time_ms}]` |
| `sensory_drive` | `modality`, `intensity` (0 to 1), `max_rate_hz` |
| `neuromodulator_pulse` | `modulator`, `level`, `timestamps`, `duration_ms` |

## recordings (`type`)

`spikes` (`neuron_set`), `voltage` (`neuron_set`, `dt_ms`, `max_neurons`),
`synaptic_current` (`receptor`: `all` | `ampa` | `nmda` | `gaba`),
`neuromodulators` (`dt_ms`), `population_rate` (`bin_ms`),
`robot_telemetry` (`channels`, `dt_ms`; needs an embodiment).

## manipulations

Synaptic: `scale_weights` (`source_neuron_set`, `target_neuron_set`,
`factor`, `from_time_ms`), `disconnect`, `receptor_block` (`receptor`,
`fraction_blocked`). Neuronal: `silence` (`from_time_ms`, `to_time_ms`),
`threshold_offset` (`offset_mv`).

## analyses (`type`)

`firing_rates`, `isi_statistics` (`recording`), `psth` (`recording`,
`align_to` timestamp, `bin_ms`, `window`), `scan_curve` (`recording`,
`measure`: `mean_rate` | `spike_count` | `steady_state_voltage`, optional
`axis` and `window`), `response_comparison` (`baseline` and `response`
windows), `neuromodulator_summary`.

## embodiment

`engine` (`webots`, `mujoco`, `unreal`, `unity`, `isaac`, `real_hexapod`),
`body` (see `library_list` section `bodies`), `world`, `duration_ms`, `mode`
(`closed_loop`, `stand`, `observe_only`), `start_pose`, `real_time_factor`,
`metrics` (`distance_travelled`, `displacement`, `mean_speed`,
`gait_regularity`, `falls`, `food_found`, `get_up_success`,
`chemotaxis_index`, `collisions`, `energy_used`).
