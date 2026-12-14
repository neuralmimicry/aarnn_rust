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
  - `webots_world/worlds/shared_fleet_neuroworld.wbt` places the BANC fly at `translation -5.1 0 0.028 rotation 1 0 0 1.5708`. The PROTO is Y-up, rotated into the ENU world, and stands nose-up on its wing tips.

## Architecture and safety constraints

- **Body.** NeuroMechFly v2 geometry: 46 meshes simplified to at most 2000 faces each, decimated further for the fleet view. Rigging comes from `rigging.yaml`, colours from `visuals.yaml`.
  - Webots-native ENU frame, X forward. No world rotation is needed.
- **Scale.** Geometric scale S ≈ 8–10, because ODE at 8 ms is unstable at real scale (about 1 mg).
  - Density follows L², so weight relative to muscle force stays as in the fly.
  - The final choice comes from milestone M1's stability sweep (decision D3).
- **Joints.** For each leg:
  - ThC: a BallJoint with 3 motors (promotion/remotion, rotation, adduction/abduction);
  - CTr: a Hinge2Joint (pitch, roll);
  - FTi: a hinge;
  - TiTa: a hinge;
  - one passive tarsal hinge with a spring, carrying claws and pulvillus contact.

  Elsewhere:
  - neck: a BallJoint with 3 motors;
  - abdomen: pitch;
  - wing hinges: BallJoints with 3 motors (stroke, deviation, pitch).
  - Halteres and antennae are rigid visuals with sensor models.

  This comes to about 200 joint rows plus about 18 contact rows, against 444 today. At the measured cubic cost, the estimate is 8 ms per step on the laptop and 17–21 ms on soak hosts. M1 measures it.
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
- [ ] M1 body.

## Validation and acceptance

- **Biomimicry audit.** A script lists every output and its muscle, joint and direction, and every input and its sense organ. It fails if any output has no muscle, any device has no neuron, or any body motion has a non-neural source.
- **Life-likeness.** The anatomy checklist renders, plus the owner's review of the renders.
- **Physics.** At most 32 ms per agent step for one fly on a soak worker. Stable for 24 h in the soak world, with no ODE errors and no memory growth.
- **Behaviour.** The M5 tests beat the shuffled controls.

## Rollout, compatibility and rollback

New names (`DrosophilaMelanogaster`, `network_drosophila_*_bio.json`) sit beside the current ones. Rollback means switching the world/config back to the current PROTOs and networks, which are archived and not deleted. The fleet switch is an Ansible change, applied in a quiet window, with the NAO and Gail links checked around it.

## Risks and mitigations

- **Physics cost.** If the M1 measurement misses the budget, options in order:
  1. Fewer passive tarsal joints.
  2. A two-DOF ThC.
  3. A sparse tree solver in the Webots fork (engine work).

  `basicTimeStep` changes only with the owner's approval.
- **Scale effects.** A scaled-up fly is not dynamically identical to a real one. The L² density rule and scaled passive stiffness keep proprioceptive dynamics close (passive forces dominate in small insects). This is documented as a known approximation (D3).
- **Wing-beat approximation (D2).** The neurons control amplitude, frequency, deviation and pitch, as real MNs do. The 200 Hz cycle itself is averaged.
- **Swap OOM.** The 14 December soak found two out-of-memory kills of an amd64 worker (3 GB cap), about 3 s after a fly was swapped onto it. Root cause pending. Re-test with the new body in M6.
- **Lost learning.** Re-importing the networks discards the current fly brains' learned state. They are archived, and the owner approves at M7.

## Surprises & Discoveries

- 2026-12-14: The deployed fly network has 418 inputs, not 428, and none is a sensory neuron. The accelerometer drives a mushroom-body neuron (APL), and the proximity sensors drive olfactory projection neurons.
- 2026-12-14: The current PROTO is Y-up and rotated into the ENU world. It stands nose-up on its wing tips with the hind legs off the ground.

## Decision Log

- **D1 (2026-12-14, owner):** "the closest to biomimicry". Outputs are real MNs driving real muscles. DNs act through the VNC. Inputs are real sensory neurons.
- **D2 (proposed):** a cycle-averaged wing beat at the 8 ms step. A stepped 200 Hz beat needs a cadence change the owner has not approved.
- **D3 (proposed):** geometric scale about 8–10 with L² density, chosen by the M1 stability sweep.
- **D4 (open, proposed):** FAFB is brain only. Give `AARNN_SLOT_09` a VNC from MANC, matched through DN/AN identities, or keep both flies on BANC (brain and VNC) and keep FAFB for brain-only studies.

## Outcomes & Retrospective

(none yet)
