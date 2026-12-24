---
name: embodied-experiments
description: Connect an AARNN network to a body and measure behaviour, in Webots, MuJoCo, Isaac, Unity or Unreal, or on the real Freenove hexapod robot. Use when the person asks a network to walk, swim, crawl, find food, get up, avoid obstacles or control any robot or animal body, or to compare behaviour between networks.
license: MIT
---

# Embodied experiments

AARNN networks can drive bodies: the body's sensors feed the sensory neurons
and the output neurons drive its motors, in a closed loop. The network
believes it controls a real body, and behaviour is measured with the same
metrics across simulators.

## The embodiment block

```json
"embodiment": {
  "engine": "mujoco",
  "body": "drosophila_banc",
  "world": "flat_ground",
  "duration_ms": 10000,
  "mode": "closed_loop",
  "start_pose": {"heading_deg": [0, 90, 180]},
  "metrics": ["distance_travelled", "mean_speed", "gait_regularity", "falls"]
}
```

- `body`: a body profile from `library_list` with `section: "bodies"`
  (aliases such as `fly`, `worm`, `freenove` work). Each lists its sensory
  and motor channel counts and the engines and worlds it supports.
- `engine`: `webots`, `mujoco`, `isaac`, `unity`, `unreal`, or `real_hexapod`.
- `world`: a body's own world (for example `nao_neuroworld`,
  `chemotaxis_plate`) or a generic one (`flat_ground`, `food_patch_arena`,
  `obstacle_course`, `uneven_terrain`).
- `mode`: `closed_loop` (default), `stand` (hold a stable stance; the only
  sensible first mode on the real robot), `observe_only` (sensors in, motors
  off).
- `start_pose`: `x_m`, `y_m`, `heading_deg`, `roll_deg`, `pitch_deg`. Lists
  make a scan (for example several roll angles for get-up tests).
- `metrics`: `distance_travelled`, `displacement`, `mean_speed`,
  `gait_regularity`, `falls`, `food_found`, `get_up_success`,
  `chemotaxis_index`, `collisions`, `energy_used`.
- Add a `robot_telemetry` recording for joint and sensor traces.

The network's sensory and output sizes must fit the body. The validator
reports a `body_mismatch` when they do not; pick the matching template or
import (for example the `celegans` template for the `celegans` body).

## Simulated bodies

Simulated runs are ordinary experiments: validate, estimate (physics time is
included), confirm, submit and poll. If validation says the engine is not
supported on this server, the server has no embodiment executor connected yet;
the spec still validates and estimates, so the person can keep it and run it
where the engine is available.

## The real hexapod (physical)

`engine: "real_hexapod"` drives a real Freenove hexapod robot. That is a
physical action (risk class R5), and it is never automatic:

1. Explain what will happen: mode, duration, and that the robot will move.
   Start with `mode: "stand"`. Real-robot runs are limited to 10 minutes,
   8 runs and real time.
2. Validate and estimate as usual and get the person's yes.
3. The person must also approve this exact submission in the AARNN web UI,
   which issues a single-use approval token for this session (the refusal
   without a token names the session). Ask them to do it and paste the token
   into `approval_token`. You cannot create, guess or reuse one; it expires
   after 5 minutes, and a new session needs a new approval.
4. The robot bridge has its own arm/disarm and emergency stop, operated by
   the person at the robot. Remind them where the stop is before the run.
5. Watch `experiment_status` closely and call `experiment_cancel` at once if
   the person asks.

Never retry a refused real-robot submission with a different spec to get
around a check.

## The shared brain's robots

The always-on shared brain has its own robot links (for example its NAO in
Webots). Experiments never use them: a `nao` body in an experiment is a
private simulated NAO. To suggest something for the shared brain, use
`shared_brain_propose`.

See `references/bodies-and-engines.md` for the bodies.
