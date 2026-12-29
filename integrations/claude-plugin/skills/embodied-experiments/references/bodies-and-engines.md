# Bodies and engines

The server's `library_list` (section `bodies`) is authoritative. Counts are
sensory and motor channels of the body profile.

| Body | Aliases | Sensory / motor | Notes |
| --- | --- | --- | --- |
| `celegans` | worm, c_elegans | 52 / 96 | world `chemotaxis_plate`; chemotaxis and food metrics |
| `drosophila_banc` | fly, drosophila, banc | 428 / 48 | adult fly; connectome-driven legs (BANC) |
| `drosophila_fafb` | fafb | 428 / 48 | adult fly, FAFB-based I/O |
| `hexapod` | freenove, hex | 38 / 18 | the only body with `real_hexapod`; world `lab_floor` |
| `nao` | | 272 / 40 | humanoid; worlds `nao_neuroworld`, `living_room` |
| `zebrafish` | fish, danio | 232 / 32 | swimming |
| `salamander_crawler` | salamander | 45 / 22 | crawling and swimming |
| `crow_corvus_corone` | | 492 / 64 | bird |
| service and education robots | keenon, ugot, xbot, botinkit, cofe, galbot | various | wheeled, legged and arm platforms |

## Engines

| Engine | Use it for |
| --- | --- |
| `mujoco` | fast, precise contact physics; the default for animals |
| `webots` | robots in furnished worlds, sound and cameras |
| `isaac` | GPU physics and large scenes |
| `unity`, `unreal` | rich visual worlds |
| `real_hexapod` | the physical Freenove hexapod (approval required every session) |

## Metrics

| Metric | Meaning |
| --- | --- |
| `distance_travelled` | path length, m |
| `displacement` | start-to-end distance, m |
| `mean_speed` | m/s |
| `gait_regularity` | 0 to 1, periodicity of leg or body cycles |
| `falls` | count |
| `food_found` | count of food items reached |
| `get_up_success` | fraction of runs that ended upright |
| `chemotaxis_index` | −1 to 1, movement up the gradient |
| `collisions` | count |
| `energy_used` | J, from actuator work |
