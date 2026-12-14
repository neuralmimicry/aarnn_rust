# Biomimetic Drosophila body, muscles, senses and connectome I/O

This is a living ExecPlan. Keep `Progress`, `Surprises & Discoveries`, `Decision Log` and `Outcomes & Retrospective` current while the work proceeds (UTC timestamps).

## Purpose and observable outcome

The owner's directive of 14 December 2026:

- "The neurons must think/believe they are controlling a real biological body."
- "The drawing of the fly robot must be as life-like a fruitfly as possible."

When this plan is done, the following will be true for the two fly robots (`AARNN_SLOT_06` DrosophilaBanc, `AARNN_SLOT_09` DrosophilaFafb):

1. **Motor output.** Every brain output is a real motor neuron (MN), identified in the connectome. It drives the muscle that MN innervates in a real fly, in that muscle's anatomical direction. Joints with no active MN return passively. No output is a dummy marker, a hash of other outputs, or a synthetic oscillator scaled by total activity.
2. **Descending neurons.** Descending neurons (DNs) reach the body only through ventral-nerve-cord (VNC) circuitry taken from the connectome, as in the fly.
3. **Sensory input.** Every brain input is a real sensory neuron class fed by the matching sense organ of the simulated body:
   - leg chordotonal organs and hair plates: joint angle and movement;
   - campaniform sensilla: load;
   - tarsal bristles: contact;
   - haltere campaniform sensilla: body rotation;
   - Johnston's organ: gravity and airflow;
   - photoreceptors, through a compound-eye sampling: vision.
4. **Appearance.** The body looks like *Drosophila melanogaster*: red compound eyes with an ommatidial lattice, aristate antennae, a tan bristled thorax, a banded abdomen, clear veined wings folded over the abdomen at rest, knobbed halteres, and segmented legs with tarsi and claws. Proportions and joint positions come from a micro-CT-derived model. It stands level on six legs.
5. **Physics budget.** One fly costs at most one agent step of physics (32 ms wall per 32 ms simulated) on a soak worker (2 CPUs, qc03 arm64 or sm01 amd64), at the unchanged 8 ms `basicTimeStep`.

Observable checks are listed under Validation and acceptance below.

## Specification authority and traceability

- `docs/specifications/distributed-whole-brain-emulator-v1.1.md`:
  - INV-015: peripheral samples keep capture time and provenance. The new senses go through the existing robot I/O path.
  - INV-016: external side effects come only from committed neural output. Muscles act only on committed MN output, and nothing moves the body without a neural cause.
- Owner rules recorded for this work:
  - **Biomimicry, not simplification.** Keep full kernels and push deeper biology.
  - **Growth is always on.**
  - **I/O covers the body.** At least one label-matched sensory or motor neuron per device. The rule was set for the NAO and applies here as it does there.
  - **Training establishes morphology.** The same growth and pruning algorithms are used for every body.
  - **Needs are learned.** No hard-wired need-to-approach behaviour.
  - **Cadence.** Changes to biological cadence (`basicTimeStep`) need the owner's approval.
- Evidence this plan starts from:
  - `scratchpad/flymap/flymap.md` (14 Dec, copied into `docs/research/drosophila-io-map-2026-12-14.md` in milestone M0): the identity and body map of the current 48 outputs and 418 inputs, from BANC v888.
  - The one-fly Webots physics profile (13 Dec, the same research note): dense-LCP cost by constraint rows.

## Prerequisites and phase boundary

- BANC v888 is available read-only on qc01 (`/home/srv-archive/connectomes/banc_v888/`) under CC BY 4.0. The local BANC v626 and FAFB v783 tables are in `data/drosophila/`.
- The flygym repository (NeLy-EPFL, Apache-2.0) supplies the NeuroMechFly v2 meshes, rigging, colours and compound-eye map. It also has the flybody (DeepMind, Apache-2.0) fly with three-DOF wings, and the Özdil et al. 2026 musculoskeletal leg model. Assets are fetched by pinned commit into a quarantined directory and converted by our own scripts. The licence and both citations are kept with every derived file.
- This plan does not deploy to the fleet. The fleet switch (milestone M7) waits for the owner's approval of the behaviour change. At that point the fly brains are re-imported, and the old fly network files and snapshots are archived first.

## Scope

- The fly body generator: the PROTO written by `scripts/build_webots_drosophila_assets.py`, or its Rust successor.
- The fly's muscle and sense layer in the Webots controllers. These live in simulation_environment:
  - `webots_world/controllers/nm_api_robot_controller/`, the fleet path;
  - `nao_nn_controller_uds`, the standalone path.
- The BANC/FAFB network import: the I/O selection and keeping connectome edges.
- The renders and physics-cost evidence.

## Non-goals

- A 200 Hz wing beat stepped by the physics engine. That needs a sub-millisecond step. The wing beat is cycle-averaged (decision D2).
- Changing `basicTimeStep` (8 ms).
- Replacing ODE. A tree (Featherstone) solver in the Webots fork remains an engine option, recorded under Risks.
- The fish, worm, NAO and hexapod bodies.

## Repository orientation

- aarnn_rust:
  - `scripts/build_webots_drosophila_assets.py` (1191 lines) writes `DrosophilaBancRobot.proto`, `DrosophilaFafbRobot.proto`, the io_alignment maps and the Webots configs. It defines `DROS_ACTUATORS_REGEX = ^dros_o_[0-9]{3}_.*$`, `build_motor_block` (the 48 output marker joints), `build_leg_chain` (planar sagittal legs) and `build_wing_joint` (one-DOF wings).
  - `scripts/build_drosophila_network_json.py` (2177 lines) builds `network_drosophila_banc.json` and `network_drosophila_fafb.json` from `data/drosophila/BANC v626` and `FAFB v783`.
    - It is a dense projection: 34 sensory nodes by default (418 in the deployed file), 20,000 hidden nodes in 512-wide layers, and 48 outputs.
    - I/O is chosen by keyword hints (`SENSORY_HINTS`, `MOTOR_HINTS`).
    - Long-range edges are folded (`--long-range-policy fold`).
    - It yields no true sensory neuron, and only 21 MNs.
  - `include/device_mapper.hpp` maps a command u in [0, 1] to `min + u*(max-min)`. Right legs use mirrored axes, so the same u means opposite anatomical directions on the two sides.
- simulation_environment:
  - `webots_world/protos/Drosophila{Banc,Fafb}Robot.proto` are copies of the generated PROTOs. `scripts/check_aarnn_webots_parity.py` checks them against aarnn_rust.
  - `webots_world/controllers/nm_api_robot_controller/neural_effectors.hpp`, `FlyEffectors`:
    - wings: a sinusoid scaled by total output activity;
    - legs: each joint takes `0.62*u[a] + 0.38*u[b]` from hashed output indices.
  - `webots_world/controllers/nao_nn_controller_uds/nao_nn_controller_uds.cpp`, `DrosophilaMotionBridge`:
    - the same hash;
    - a twitch fallback (`NM_DROS_TWITCH_FALLBACK`, on by default);
    - an activity-scaled lift force from an altitude controller.
  - The NAO+ work is the model to follow for label contracts: `nao_label_contract.hpp`, `nao_body.hpp` and `nao_senses.hpp`.
- aarnn_rust, added in M1:
  - `tools/drosophila-body/` is a standalone Rust crate (its own `[workspace]`) that reads a pinned flygym checkout as untrusted data and writes the body. Build and run:

    ```bash
    cd tools/drosophila-body
    CARGO_TARGET_DIR=$HOME/.cache/aarnn-targets/fly-body cargo build --release --offline
    $HOME/.cache/aarnn-targets/fly-body/release/drosophila-body --assets <flygym checkout at a63dc91a> --repo ../..
    ```

    The defaults are S = 8 and L³ density. `--report` prints masses, stance, rows and the DOF table; `--proto-only --proto-out <file>` writes a variant PROTO for sweeps.
  - `webots_world/protos/DrosophilaMelanogaster.proto` and `webots_world/protos/meshes/drosophila_melanogaster/` (OBJ meshes, `textures/`, `LICENSE`, `NOTICE`, `body_spec.json`) are its outputs. Do not edit them by hand.
  - `webots_world/controllers/drosophila_hold_neutral/` is the M1 test controller. It only holds the neutral pose: `mode=hold` (position hold at `torque_frac` × maxTorque), `mode=pd` (torque mode, a PD law to the neutral angles) and `mode=passive` (zero torque).
  - `webots_world/worlds/shared_fleet_neuroworld.wbt` places the BANC fly at `translation -5.1 0 0.028 rotation 1 0 0 1.5708`. The PROTO is Y-up, rotated into the ENU world, and stands nose-up on its wing tips.

## Architecture and safety constraints

- **Body.** NeuroMechFly v2 geometry: the simplified meshes, fused per rigid body and thinned by vertex clustering to keep the repository small (82 OBJ files, about 5.4 MB, plus 11 PNG textures, about 2.5 MB). Rigging comes from `rigging.yaml`, colours from `visuals.yaml`. Bristles, leg hairs, claws, pulvilli and all textures are procedural (original work, MIT).
  - Webots-native ENU frame, X forward. No world rotation is needed.
  - Collision uses primitives only (capsules, and spheres at the tarsal tips). Meshes are visual only. Wings and bristles have no boundingObject.
- **Scale.** Geometric scale S = 8 with real (L³) density, and Froude-scaled torques, stiffness and damping (decision D3, from the M1 sweep). ODE at 8 ms is unstable at real scale (about 1 mg).
  - Lengths × S, masses × S³, inertias × S⁵, torques and stiffness × S⁴, damping × S^4.5, speeds ÷ √S. The model's time runs √8 ≈ 2.8× slower than the real fly's.
  - The generator also writes S = 10/12 and the L² density rule (`--scale`, `--mass-rule l2`) for comparison.
- **Joints.** Webots `BallJoint` mis-maps its motor axes when the parent is rotated and ignores initial positions, so no BallJoint is used (decision D5). A 3-DOF joint is a `Hinge2Joint` → a light link solid → a `HingeJoint`. For each leg:
  - ThC: 3 motors (`thc_yaw`, `thc_pitch` = promotion/remotion, `thc_roll` = rotation), as Hinge2 (yaw, pitch) + link + Hinge (roll);
  - CTr: a Hinge2Joint (`ctr_pitch`, `ctr_roll`); the trochanter is fused with the femur, as in the NeuroMechFly mesh;
  - FTi: a hinge (`fti`);
  - TiTa: a hinge (`tita`);
  - one passive sprung hinge between tarsomere 1 and the fused tarsomeres 2–5 (`tata`, sensor only), carrying the claws, the pulvilli and the contact sphere.

  Elsewhere:
  - neck: 3 motors, as Hinge2 (yaw, pitch) + link + Hinge (roll);
  - abdomen: one pitch motor; flybody's seven abdominal joints are lumped in series (range × 7, stiffness and damping ÷ 7);
  - wings: 3 motors each (stroke, deviation, pitch) on a kinematic chain of physics-less hinges; the wing mass is lumped into the thorax (D2, D6);
  - halteres, antennae and proboscis: rigid visuals; their sensor models come in M3.

  Measured: 280 joint rows; 298 rows with the motors in position hold and 6 contacts; 252 rows with the motors in torque mode (the M2 muscle mode). The legacy fly has 444 joint rows.
- **Muscles.**
  - Each MN drives one muscle model.
  - Activation dynamics: rise and decay constants by MN class (slow/tonic SETi, fast/phasic FETi).
  - Force from activation, length and velocity (Hill-type), times a moment arm. Moment arms come from the musculoskeletal model where it covers the joint.
  - The torque is applied with the joint motor in force mode.
  - Passive stiffness and damping per joint follow Hooper et al. 2009, scaled.
  - Agonists add and antagonists subtract.
  - Direction comes from the anatomical table, which carries the side mirroring. No "u" flip hack.
- **Wings.** Asynchronous power is gated by the power MNs (DLM/DVM). Until those are outputs, it is gated by DNp31 through its connectome edges.
  - Steering MNs (b1–3, i1–2, iii, iv) set each side's stroke amplitude, deviation and angle of attack.
  - Tension MNs (ps1–2, tp) set frequency.
  - Quasi-steady, cycle-averaged aerodynamic forces are applied at the wing bases. The wing pose shows the stroke envelope.
  - No altitude controller. No lift that depends on total activity.
- **Senses.** Each channel is bound to a BANC sensory class (flymap section 5):
  - joint angle and velocity → chordotonal claw/club/hook;
  - ThC/CTr position → hair plates;
  - tarsal force → campaniform sensilla;
  - tarsal contact → bristles;
  - rotation → haltere campaniform sensilla;
  - gravity, acceleration and airflow → Johnston's organ and the prosternal hair plate;
  - vision → about 721 ommatidia per eye from `ommatidia_id_map.npy`, with pale/yellow types as in NeuroMechFly v2.
- **Network import.**
  - Outputs: MNs chosen per muscle and direction, at least one each. This covers the full leg set, the wing steering, tension and power MNs, and the neck and abdomen MNs where the body has the joint.
  - Inputs: sensory neurons per device class.
  - Hidden: DNs, the VNC premotor interneurons feeding the chosen MNs, and the brain core.
  - Connectome edges must survive the import. Edge retention is measured (DN→IN→MN paths kept, the premotor input share per MN). If the dense, folded projection loses them, the import moves to the sparse backend.
  - Growth stays on.
- **Fleet safety.** The new flies come in as new PROTO and network names behind a world/config switch. The fleet keeps the current flies until M7.

## Milestones

Each milestone is independently verifiable. None changes the running fleet before M7.

- **M0 – Evidence record.** Copy the I/O map, the physics profile and the licence check into `docs/research/drosophila-io-map-2026-12-14.md`. Add the MN-to-muscle table (`mn_joint_map.csv`) and the DN routing (`dn_routing.csv`) as tables in `docs/research/drosophila-io-map-2026-12-14/`. *Check:* the files exist, their numbers match the scratchpad, and the BANC citation and CC BY notice are present.
- **M1 – Life-like body with anatomical joints (no brain change).**
  - Behaviour at the end: a new generator mode writes `DrosophilaMelanogaster.proto` from pinned flygym assets.
  - With a test controller that holds the neutral pose, the fly stands level on six tarsi and stays stable for 120 s simulated.
  - *Checks:*
    - a scale/density stability sweep;
    - ms per step, measured on the laptop and on one soak-class host, against the 32 ms budget;
    - renders (side, top, front, three-quarter) placed beside the reference description and photographs of *D. melanogaster*, judged against an anatomy checklist (eyes, arista, bristles, tergite bands, wing venation, halteres, tarsal claws, proportions).
  - Safe: nothing in the fleet uses it yet.
- **M2 – Muscles.**
  - `fly_body.hpp` (label contract, anatomical table) and `fly_muscles.hpp` in nm_api_robot_controller.
  - The 21 current MNs drive their own muscles, using the table in the research note. Every other joint is passive.
  - Removed for the new body: the hash, the twitch and the activity lift. The current fly keeps them until M7.
  - *Checks:*
    - unit tests for the direction table (left/right mirror), activation dynamics and passive return;
    - a one-fly probe: stimulating each MN alone moves only its joint, in the documented direction.
- **M3 – Senses.**
  - Proprioceptors, tarsal force and contact, haltere, Johnston's organ and the compound eyes, exposed as `dros_s_*` channels.
  - Each channel names its BANC sensory class (label contract).
  - *Check:* a probe reads every channel and confirms that deflecting a joint or loading a foot changes only the matching channels.
- **M4 – Connectome I/O re-import.**
  - The builder selects MN outputs per muscle and direction, sensory inputs per device class, and keeps DN→VNC→MN edges.
  - It writes `network_drosophila_banc_bio.json` (BANC, brain and VNC).
  - For FAFB, which is brain only, decision D4 applies.
  - *Checks:*
    - every device has at least one label-matched neuron;
    - edge-retention report: the share of each MN's premotor input kept;
    - every DN has a path to the MNs;
    - the network loads in the runner, and growth is on.
- **M5 – Closed-loop behaviour.**
  - No gait is hard-wired. All tests run against random and shuffled controls:
    - Resistance reflexes appear from chordotonal→MN loops.
    - Activating BDN2 or oDN1 (DNg100/DNg97) gives forward walking (Bidaye et al. 2020).
    - DNa02 asymmetry gives turning.
    - The flight DNs gate the wings.
  - *Check:* metrics and video, against the same body with shuffled I/O labels.
- **M6 – Pace in the distributed world.** Two flies in the soak topology. *Check:* the per-worker cost of one fly is ≤ 32 ms per agent step on qc03 and on sm01, and handoffs between amd64 and arm64 work (see the swap OOM finding under Risks).
- **M7 – Fleet switch (owner approval).**
  - Archive the current fly networks and snapshots.
  - Deploy the new PROTOs, controllers and networks through Ansible.
  - Check that the shared brain and the NAO link are unaffected.

## Progress

- [x] 2026-12-14 07:15Z: Read-only identity map of the 48 outputs and 418 inputs, from BANC v888 on qc01 (agent study):
  - outputs: 27 DNs and 21 MNs;
  - 12 of 26 joints covered by an MN;
  - no flexors;
  - no sensory neurons among the inputs;
  - both controllers drive the joints through a hash.
- [x] 2026-12-13: One-fly physics profile. The 48 marker joints are 65 % of the constraint rows and about 90 % of the cost. No allowed parameter reaches real time.
- [x] 2026-12-14 07:25Z: flygym licence checked (Apache-2.0; assets in-repo under `src/flygym/assets/model/`). Asset inventory:
  - 46 simplified meshes;
  - `rigging.yaml`, `visuals.yaml`, `compound_eye.npz`, `ommatidia_id_map.npy`;
  - flybody `fruitfly.xml`;
  - the musculoskeletal leg model.
- [x] 2026-12-14 07:32Z: M0 evidence record: `docs/research/drosophila-io-map-2026-12-14.md` (I/O map, physics profile, asset licence) and its tables in `docs/research/drosophila-io-map-2026-12-14/`.
- [x] 2026-12-14 07:37Z: M1 assets. flygym pinned at commit `a63dc91a7ce432452e6521c2f3dcc1a7c2c7c6bc` (NeLy-EPFL/flygym, Apache-2.0), copied as untrusted data to `~/.cache/aarnn-assets/flygym-<sha>/` (outside the repository; `SOURCE_COMMIT` records the SHA). Nothing from it is executed; the Rust generator parses it.
- [x] 2026-12-14 07:48Z: Webots joint tests. `BallJoint` mis-maps motor axes under a rotated parent; `Hinge2Joint` and `HingeJoint` behave as documented (D5).
- [x] 2026-12-14 08:26Z: Generator `tools/drosophila-body` and `DrosophilaMelanogaster.proto` written (82 meshes, 11 textures, `LICENSE`, `NOTICE`, `.license` sidecars, `LICENSES/Apache-2.0.txt`, `LICENSING-EXCEPTIONS.md` entry).
- [x] 2026-12-14 08:29Z: Smoke run (S = 10, L²) stands on six tarsi. It showed Webots "light and oblong" warnings on the leg solids, fixed by bounding the principal-moment ratio at 12 (D8). No warnings since.
- [x] 2026-12-14 08:30–08:41Z: Scale/density sweep in position hold (S ∈ {8, 10, 12} × {L², L³}, 125 s each).
- [x] 2026-12-14 08:41–08:47Z: The same sweep with the motors in torque mode (PD to the neutral pose).
- [x] 2026-12-14 08:47–08:52Z: S = 8, L³ repeats: no controller, passive, hold and PD repeats.
- [x] 2026-12-14 08:53Z: Legacy `DrosophilaBancRobot` re-measured in the same session: 63.71 ms median, 71.88 ms p95 (50.7 ms on 13 December under a lighter load).
- [x] 2026-12-14 08:55–09:01Z: Renders of the new and the legacy fly from the same viewpoints, in `docs/research/drosophila-body-renders/`.
- [x] 2026-12-14 09:03Z: Generator dead code removed; the regenerated outputs are byte-identical.
- [x] M1 body, on the laptop. D3 decided. **Not done:** the soak-class host measurement (the cluster is off limits during the 24 h soak; move it to M6), and the owner's review of the renders.
- [x] 2026-12-14 09:10Z: M1b started: an appearance pass from the coordinator's review of the M1 renders (wings, abdomen, palette, bristles, ocelli, head close-up). Visual nodes only.
- [x] 2026-12-14 09:10–09:18Z: Mesh diagnosis. The NeuroMechFly simplified meshes contain zero-volume fins (fold-backs and non-manifold edges); these are the "thin flaps" and the face seam. Visual-only remesh written (D10).
- [x] 2026-12-14 09:18–09:32Z: Palette, abdomen bands, named bristles, ocelli, antennae, retracted proboscis, flat glassy wings and the fitted wing fold (D10–D13). Five views re-rendered several times; the final set is in `docs/research/drosophila-body-renders/new_*.jpg`.
- [x] 2026-12-14 09:33–09:39Z: Physics check against M1. The `--report` masses, COM, rows, stance and the PROTO's `physics` and `boundingObject` nodes are unchanged; only the wing rest angles and the wing stroke lower limits differ. A repeat of the S = 8, L³ position-hold run gives the same stance (1.183 real mm, tilt 0.048°, 6 contacts, joint drift 0.0057 rad) at 22.95 / 26.50 ms median / p95 (M1: 24.97 / 28.42 ms).

### M1 results (2026-12-14, laptop)

All runs: Webots R2027a in the soak container image (`--network=none --cpus=2 --memory=3g`), `basicTimeStep` 8, one fly on a flat floor, auto-disable off. Timing is ms of wall time per 32 ms agent step, median and p95 over simulated 5–35 s. Stability is measured over 5–125 s. The laptop load average was about 6.5 throughout.

Scale/density sweep, motors in position hold at 0.25 × maxTorque (`mode=hold`):

| S | density | median / p95 ms | result | height (real mm) | tilt | joint drift max |
|---|---|---|---|---|---|---|
| 8 | L² | (14.6 / 17.5, invalid) | NaN explosion before the 5 s warm-up ended | – | – | – |
| 8 | L³ | 25.04 / 28.64 (repeat 24.97 / 28.42) | stable, 6 contacts | 1.183 | 0.048° | 0.0057 rad |
| 10 | L² | 25.90 / 29.55 | stable, 6 contacts | 1.183 | 0.043° | 0.0052 rad |
| 10 | L³ | 23.95 / 27.43 | stable, 6 contacts | 1.183 | 0.047° | 0.0057 rad |
| 12 | L² | 23.48 / 27.27 | stable, 6 contacts | 1.182 | 0.042° | 0.0050 rad |
| 12 | L³ | 25.11 / 28.86 | stable, 6 contacts | 1.182 | 0.047° | 0.0058 rad |

The same sweep with the motors in torque mode and a PD law to the neutral angles (`mode=pd`, gain 2, clamp 0.25 × maxTorque):

| S | density | median / p95 ms | tilt | joint drift max / mean |
|---|---|---|---|---|
| 8 | L² | 12.37 / 15.83 | 1.02° | 0.084 / 0.024 rad |
| 8 | L³ | 12.47 / 18.59 (repeat 10.65 / 12.96) | 0.94° | 0.085 / 0.024 rad |
| 10 | L² | 11.43 / 14.13 | 0.99° | 0.085 / 0.024 rad |
| 10 | L³ | 11.84 / 13.90 | 0.89° | 0.086 / 0.024 rad |
| 12 | L² | 10.66 / 13.02 | 0.94° | 0.086 / 0.024 rad |
| 12 | L³ | 12.00 / 13.92 | 0.84° | 0.087 / 0.024 rad |

Every stable run: 6 contacts (one per tarsal tip) at every step, no horizontal drift (< 0.001 real mm), velocity RMS 0, no ODE or Webots warnings. The largest joint drift is always the passive tarsal joints settling under load; the motorised joints drift less.

S = 8, L³ (the chosen body) in other modes:

| mode | median / p95 ms | result |
|---|---|---|
| no controller (motors hold at full maxTorque) | 18.73 / 22.07 | stable, 6 contacts, height 1.198 real mm, tilt 0.20° |
| passive (zero torque everywhere) | 12.63 / 16.24 | collapses at 3.0 s (tilt 73°, up to 31 contacts), as expected without muscle tone |
| legacy `DrosophilaBancRobot`, same session | 63.71 / 71.88 | 3.2 contacts on average, wanders 68 mm, tilts up to 30° |

Against the budgets: in torque mode, the M2 muscle mode, the new body costs 10.7–12.5 ms median on the laptop. That meets the 12.8 ms target and is 5–6× cheaper than the legacy fly under the same load (4–5× against the 50.7 ms recorded on 13 December). Position hold costs 25 ms, inside the 32 ms budget but over 12.8 ms. That mode is only for this test and for no-controller runs.

Mass (S = 8, L³): 1.0043 mg real (5.14 × 10⁻⁴ kg model). Fractions: thorax with wings and halteres 31.4 %, head 14.8 %, abdomen 44.8 %, legs 1.51 % each. The masses are NeuroMechFly v2's. At flybody's densities the head would be 0.122 mg (NeuroMechFly 0.150), the abdomen 0.382 mg (0.450), the thorax 0.340 mg (0.307) and three legs 0.056 mg (0.043). Stance height is 1.18 real mm at the thorax origin.

Renders (1280 × 960, software GL under xvfb), in `docs/research/drosophila-body-renders/`: `new_{side,top,front,threequarter,head}.jpg` and `legacy_{side,top,front,threequarter,head}.jpg`, from the same camera positions. The `new_*` files are the M1b body (the M1 versions are in the git history at commit `e7c60053`).

Anatomy checklist (new body, as of M1b):

| feature | status | gap |
|---|---|---|
| Proportions | NeuroMechFly v2 meshes (micro-CT of an adult female), scaled uniformly; the head, thorax, abdomen and proboscis visuals are remeshed to remove the meshes' fins (D10) | none at this level of detail |
| Head: compound eyes | red, hexagonal ommatidial texture, 721 facets per eye (the NeuroMechFly count) | the facets are a texture with a normal map, not geometry |
| Head: antennae, arista | scape and pedicel, a rounded funiculus (an ellipsoid fitted to the NeuroMechFly funiculus) and a feathery arista with procedural branches | smooth fitted shapes, not the scanned surfaces; rigid; Johnston's organ comes with M3 |
| Head: proboscis | rostrum and haustellum meshes, folded under the head at rest, labellum visible under the face (D11) | visual only and fixed in the retracted pose; extension needs a proboscis joint (later) |
| Head: ocelli, head bristles | three small glossy dark ocelli in a triangle on the vertex; 7 named bristles per side (ocellar, postvertical, inner and outer vertical, proclinate orbital, two reclinate orbitals) | no pigmented ocellar triangle around the lenses; bristle sites are placed by rule, not traced from a specimen |
| Thorax | yellowish-brown, the scutum duller and browner than the head; 12 named macrochaetae per side (2 humerals, 2 notopleurals, 2 supra-alars, 2 post-alars, 2 dorsocentrals, 2 scutellars), 0.28–0.45 × the thorax length, curved back; microchaetae as a fine dark stipple in the texture | sites come from fractions of the thorax bounding box, not traced; the stipple is a planar projection and smears on the steep pleura |
| Abdomen | NeuroMechFly segment meshes (A1+A2, A3–A6); female pattern: warm yellow-tan tergites with dark brown-black bands on the posterior margin of each tergite, broadest dorsally and narrowing laterally; the terminal segment is banded with a dark tip | one pitch joint (flybody's seven are lumped); female only: a male variant (A5–A6 solid black) is a later option; from above, the A1+A2 mesh shows a pale step where it meets A3 |
| Wings | glassy smoky-grey membrane (alpha 0.30, roughness 0.08) with dark costa, L1–L6, humeral, anterior and posterior crossveins and a marginal fringe; folded over the abdomen at rest, left over right (D12, D13); 3 motors each | the venation is procedural on the NeuroMechFly outline, not traced from a specimen; the flat rigid membrane rises about 10° above the abdomen toward the tip; the basal 45 % of each wing passes into the thorax side because the hinge sits low; kinematic (no physics); no aerodynamics yet (M2/M5) |
| Halteres | knobbed NeuroMechFly meshes | rigid; sensor model in M3 |
| Legs | pale tan, darker distally; coxa, trochanter-femur, tibia, tarsomere 1, tarsomeres 2–5; short light-brown hairs; 7 motors and 1 passive joint each | the trochanter is fused with the femur and tarsomeres 2–5 are fused (one passive joint instead of four) |
| Claws, pulvilli | dark curved claws and pale pulvilli on every leg | visual only; contact is a sphere at the tarsal tip |
| Neck | 3 motors | none |
| Joint ranges | front legs from the musculoskeletal model (Özdil 2026); middle and hind ThC and all TiTa from flybody widths centred on the neutral pose | the middle and hind CTr and FTi reuse the front-leg (T1) ranges until T2/T3 data are used |
| Neutral pose | NeuroMechFly neutral pose on six tarsi | the mid-leg FTi neutral is 99.3° instead of 103.0° so that all six tips touch the floor (D7) |

M1b before → after (the coordinator's review of the M1 renders; the target is a photograph of a resting female):

| item | M1 (before) | M1b (after) |
|---|---|---|
| Wings | nearly invisible: clear membrane (alpha 0.16), thin veins, the NeuroMechFly wing mesh's fins drew dark zigzags, and the NeuroMechFly rest pose put the wings 0.21–0.36 mm inside the body | flat two-sided membrane on the hull of the NeuroMechFly outline, smoky grey (alpha 0.30, roughness 0.08); veins thicker and dark brown (costa widest); a fitted fold lays both wings over the abdomen, left over right, with the abdomen bands visible through them |
| Abdomen | cream tergites, black bands, an orange tip from `visuals.yaml` | warm yellow-tan tergites; dark brown-black bands on the posterior margins, broad dorsally and narrowing laterally; the tip is banded and dark (female) |
| Palette | orange head and thorax; darker tan legs | head tan (0.68, 0.53, 0.31), thorax a duller brown (0.64, 0.50, 0.31), legs pale tan (0.80–0.84, 0.67–0.72, 0.45–0.51); the brick-red eyes are unchanged |
| Bristles | spiky: hairs drew 1.25× their set length (a `curved_hair` step bug), thick (9 µm radius), black leg hairs, unnamed sites (20 of 24 thoracic sites found the surface) | 24 named thoracic macrochaetae and 14 head bristles, 5.5 µm radius, set lengths, curved back close to the cuticle; light-brown leg hairs; microchaetae as a dark stipple in the thorax texture |
| Ocelli | a bone-shaped dark patch in the head texture | three small glossy dark lenses in a triangle on the vertex |
| Head close-up | thin flaps and a vertical seam down the face (fins in the simplified head mesh); antennae as raw meshes; the proboscis at the NeuroMechFly pose, not folded | remeshed head without fins or seam; scape, pedicel and rounded funiculus with the arista; the proboscis folded under the head |

The legacy fly, for comparison, is built from primitives: spheres and capsules, legs as separate capsules with gaps, eyes as clusters of red spheres, bands as boxes. It is Y-up and rotated into the world.

## Validation and acceptance

- **Biomimicry audit.** A script lists every output and its muscle, joint and direction, and every input and its sense organ. It fails if any output has no muscle, any device has no neuron, or any body motion has a non-neural source.
- **Life-likeness.** The anatomy checklist renders, plus the owner's review of the renders.
- **Physics.** At most 32 ms per agent step for one fly on a soak worker. Stable for 24 h in the soak world, with no ODE errors and no memory growth.
- **Behaviour.** The M5 tests beat the shuffled controls.

## Rollout, compatibility and rollback

New names (`DrosophilaMelanogaster`, `network_drosophila_*_bio.json`) sit beside the current ones. Rollback means switching the world/config back to the current PROTOs and networks, which are archived and not deleted. The fleet switch is an Ansible change, applied in a quiet window, with the NAO and Gail links checked around it.

## Risks and mitigations

- **Physics cost.** M1 measured 10.7–12.5 ms per agent step on the laptop with the motors in torque mode, and 25 ms in position hold (see M1 results). The 13 December profile put the soak hosts at about 2.1–2.6× the laptop's cost, which would give roughly 22–33 ms in torque mode: at or just under the 32 ms budget. Not yet measured (M6). Keep the motors in torque mode once the muscles drive them (M2); do not leave a fleet fly in position hold. If a soak host misses the budget, options in order:
  1. Fewer passive tarsal joints.
  2. A two-DOF ThC.
  3. A sparse tree solver in the Webots fork (engine work).

  `basicTimeStep` changes only with the owner's approval.
- **Scale effects.** A scaled-up fly is not dynamically identical to a real one. D3 keeps real density and Froude-scales torques, stiffness and damping, so gravity, inertia and passive forces keep their real ratios and only the time scale stretches (√8 ≈ 2.8×). The proprioceptive and muscle time constants in M2/M3 must be stretched by the same factor, or the model's reflexes will run fast relative to its body. This is documented as a known approximation (D3).
- **Passive collapse.** With zero torque the body falls over in 3 s. That is physical (a real fly also needs muscle tone), but it means M2 must give the leg muscles resting tone from the start, or a silent network drops the fly.
- **Wing-beat approximation (D2).** The neurons control amplitude, frequency, deviation and pitch, as real MNs do. The 200 Hz cycle itself is averaged.
- **Swap OOM.** The 14 December soak found two out-of-memory kills of an amd64 worker (3 GB cap), about 3 s after a fly was swapped onto it. Root cause pending. Re-test with the new body in M6.
- **Lost learning.** Re-importing the networks discards the current fly brains' learned state. They are archived, and the owner approves at M7.

## Surprises & Discoveries

- 2026-12-14: The deployed fly network has 418 inputs, not 428, and none is a sensory neuron. The accelerometer drives a mushroom-body neuron (APL), and the proximity sensors drive olfactory projection neurons.
- 2026-12-14: The current PROTO is Y-up and rotated into the ENU world. It stands nose-up on its wing tips with the hind legs off the ground.
- 2026-12-14 (M1): Webots `BallJoint` mis-maps its three motor axes when the parent solid is rotated, and it ignores the initial positions. Hinge2Joint (axis 2 given in the parent frame at the zero configuration) and HingeJoint behave as documented, so 3-DOF joints are Hinge2 + link + Hinge (D5).
- 2026-12-14 (M1): Torque mode roughly halves the cost. A motor in position control adds one ODE row per motor; `setTorque` turns that off. Position hold costs 25 ms per step, torque mode 10.7–12.5 ms, for the same body. M2's force-mode muscles are therefore also the cheap mode.
- 2026-12-14 (M1): With no controller, Webots motors start in position control at the joint position with full maxTorque, so the fly stands (18.7 ms). Zero torque collapses it in 3 s.
- 2026-12-14 (M1): S = 8 with L² density exploded to NaN within the first 5 s in position hold, but was stable in torque mode. Every other variant was stable in both modes. L³ (8× the mass at S = 8) gives the margin.
- 2026-12-14 (M1): Webots flags a solid as "light and oblong" when its smallest inertia is below 1e-5 and the ratio of the largest to the smallest exceeds 15. The real leg segments trip it at every scale. Bounding each principal moment at ≥ 1/12 of the largest removes the warnings (D8).
- 2026-12-14 (M1): The NeuroMechFly neutral pose does not put the six tarsal tips in one plane with the thorax level: the front tips sit 0.27 mm higher than the hind tips. The robot frame is the front–hind tip plane (thorax 5.4° nose-down in it), and the middle legs' FTi neutral moves 3.7° (D7).
- 2026-12-14 (M1): The NeuroMechFly masses differ from flybody's: head 0.150 vs 0.122 mg, abdomen 0.450 vs 0.382 mg, thorax 0.307 vs 0.340 mg. The implied NeuroMechFly densities are 0.65–0.92 g/cm³. The body keeps the NeuroMechFly masses, so its fractions (head 14.8 %, thorax 31.4 %, abdomen 44.8 %) are NeuroMechFly's, not a textbook split.
- 2026-12-14 (M1): The legacy fly costs 63.7 ms per step under today's laptop load (50.7 ms on 13 December). Compare costs within one session only.
- 2026-12-14 (M1b): The NeuroMechFly `simplified_max2000faces` meshes contain zero-volume fins: surfaces that fold back on themselves, with non-manifold edges. They render as thin flaps, dark zigzags on the wings and a seam down the face. The physics (capsule fits and inertia from these meshes) is kept exactly as in M1; only the visuals are replaced (D10).
- 2026-12-14 (M1b): The NeuroMechFly wing rest pose puts the wings 0.21 mm (right) and 0.36 mm (left) inside the thorax and abdomen, with their medial margins 0.65 mm past the midline. Seen from above, the M1 wings were hidden in the body; this, not only the low alpha, made them look absent.
- 2026-12-14 (M1b): `curved_hair` drew every hair 1.25× its set length (5 steps of `len / 4`). Fixed; the arista branches and claws were rescaled to keep their M1 size.

## Decision Log

- **D1 (2026-12-14, owner):** "the closest to biomimicry". Outputs are real MNs driving real muscles. DNs act through the VNC. Inputs are real sensory neurons.
- **D2 (proposed):** a cycle-averaged wing beat at the 8 ms step. A stepped 200 Hz beat needs a cadence change the owner has not approved.
- **D3 (2026-12-14, decided in M1):** geometric scale S = 8, real (L³) density, Froude-scaled torques, stiffness and damping. Of the stable options it is the closest to the real fly: the smallest scale, the real density, and the shortest time stretch (√8 ≈ 2.8×). It was stable in position hold, torque mode and with no controller, with 6 contacts, tilt ≤ 0.05° (hold) or 0.94° (PD) and no drift; S = 8 with L² was not (NaN in hold). Cost: 10.7–12.5 ms per step in torque mode and 25 ms in hold, on the laptop. Larger scales were not cheaper by more than run-to-run noise.
- **D4 (open, proposed):** FAFB is brain only. Give `AARNN_SLOT_09` a VNC from MANC, matched through DN/AN identities, or keep both flies on BANC (brain and VNC) and keep FAFB for brain-only studies.
- **D5 (2026-12-14, M1):** no `BallJoint`. ThC and neck are Hinge2 (yaw, pitch) → a link solid (half the coxa mass for legs, 2 % of the head mass for the neck) → Hinge (roll). The yaw–pitch–roll order matches flygym's intrinsic joint order.
- **D6 (2026-12-14, M1):** wings are a kinematic chain of three physics-less hinges with the wing mass lumped into the thorax. They cost no ODE rows and are held folded at rest. Wing forces come later as cycle-averaged forces at the wing bases (D2).
- **D7 (2026-12-14, M1):** stance. The robot frame is the plane through the front and hind tarsal tips (thorax 5.43° nose-down in it), and the middle legs' FTi neutral changes from 103.00° to 99.32° so that all six tips touch (residual 3.5e-7 mm). This is the smallest change found to the NeuroMechFly neutral pose.
- **D8 (2026-12-14, M1):** inertia regularisation. Each solid's principal moments are bounded at ≥ 1/12 of the largest (and the triangle inequality is kept). This changes only rotational inertia about the long axis of thin leg segments. It removes the Webots edge-case warnings and does not change masses or centres of mass.
- **D9 (2026-12-14, M1):** joint ranges. Front legs use the musculoskeletal model (Özdil 2026), widened only where the neutral angle fell outside. Middle and hind ThC and all TiTa use flybody's range widths centred on the neutral pose. Middle and hind CTr and FTi reuse the front-leg ranges until T2/T3 musculoskeletal data are used. The passive tarsal joint uses flybody's ±0.36 rad. Neck and abdomen use flybody's ranges with the axis signs mapped. Passive stiffness and damping are flybody's values, Froude-scaled. The brief named Hooper et al. 2009 as the source; flybody's values were used as the nearest packaged per-joint set, and checking them against Hooper's measurements is open.
- **D10 (2026-12-14, M1b):** visual-only remeshing. The head, thorax, abdomen segments and proboscis are shown as remeshed copies of the NeuroMechFly meshes: inside/outside from the winding number along axis-aligned rays (fins cancel), surface nets on a grid sized for a target face count (5000 for the head and thorax, 2000 per abdomen segment, 2500 for the proboscis), with exact ray crossings as vertices, then Taubin smoothing. Masses, inertia, capsules and bounding objects are still computed from the source meshes, so the physics is unchanged.
- **D11 (2026-12-14, M1b):** the proboscis visual is posed retracted (folded under the head) and fixed to the head; the head collider is unchanged and still excludes it. Proboscis extension needs its own joint and motor neuron, which is later work.
- **D12 (2026-12-14, M1b):** wings are a flat, two-sided membrane (64 × 14 grid) on the convex hull of the NeuroMechFly wing outline, with the venation, tint and fringe in a texture whose UVs match the hull. Membrane alpha 0.30 and roughness 0.08 for a glassy sheen. The venation is procedural (costa, L1–L6, humeral, anterior and posterior crossveins), not traced from a specimen.
- **D13 (2026-12-14, M1b):** wing fold rest pose. A grid search over stroke, deviation and pitch corrections to the NeuroMechFly rest lays each wing on a height map of the thorax and abdomen with ≥ 0.01 mm clearance over the distal 55 % of the span and the medial margin 0.30 mm past the midline. The right wing is fitted first and added to the height map; the left wing lies over it. Rest angles (rad, stroke / deviation / pitch): right −1.508 / −0.100 / −0.154, left −1.483 / 0.075 / 0.146 (NeuroMechFly −1.833 / −0.250 / −0.104). The stroke lower limits follow the rest (rest − 0.05 rad). The wings are kinematic (D6), so this changes no ODE rows and no mass.
- **D14 (2026-12-14, M1b):** palette. Hues move from `visuals.yaml` toward a resting female *D. melanogaster*: head (0.68, 0.53, 0.31), thorax (0.64, 0.50, 0.31), legs (0.80–0.84, 0.67–0.72, 0.45–0.51), abdomen tan (0.78, 0.61, 0.36) with bands (0.10, 0.07, 0.045). The eyes and the arista keep the `visuals.yaml` colours.

## Outcomes & Retrospective

- **M1 (2026-12-14, laptop):** the new body stands level on six tarsi for 120 s in every stable mode, with 52 anatomically named motors, 6 passive tarsal joints, primitive-only collision and textured NeuroMechFly meshes. In torque mode, the mode the muscles will use, it costs 10.7–12.5 ms per agent step against 63.7 ms for the legacy fly in the same session. Still open from M1: the soak-host measurement (M6), the owner's review of the renders, T2/T3-specific CTr and FTi ranges, and a check of the passive parameters against Hooper et al. 2009. Nothing in the fleet uses the body yet.
- **M1b (2026-12-14, laptop):** appearance pass from the coordinator's review: glassy wings with dark veins folded over the abdomen, a female abdomen pattern, a duller palette, named bristles at the right thickness, three lens ocelli, and a head close-up without flaps or seam, with segmented antennae and a folded proboscis. The physics is unchanged (same report and physics nodes; same stance in the hold run). Still open: traced venation, an ocellar triangle, scanned antennal shapes, the wing base passing into the thorax side, the male variant, and the owner's review of the new renders.
