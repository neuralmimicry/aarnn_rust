# Biomimetic Drosophila body, muscles, senses and connectome I/O

This is a living ExecPlan. Keep `Progress`, `Surprises & Discoveries`, `Decision Log` and `Outcomes & Retrospective` current while the work proceeds (UTC timestamps).

## Purpose and observable outcome

The owner's directive of 14 December 2026:

- "The neurons must think/believe they are controlling a real biological body."
- "The drawing of the fly robot must be as life-like a fruitfly as possible."

When this plan is done, the following will be true for the two fly robots (`AARNN_SLOT_06` DrosophilaBanc, the female fly on BANC v888; `AARNN_SLOT_09` DrosophilaFafb, which becomes the male fly on the male CNS connectome v1.0, D4):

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
  - `webots_world/worlds/shared_fleet_neuroworld.wbt` placed the BANC fly at `translation -5.1 0 0.028 rotation 1 0 0 1.5708`. The PROTO is Y-up, rotated into the ENU world, and stands nose-up on its wing tips. M7 replaces slots 06 and 09 with the new bodies (below).
- aarnn_rust, changed in M2:
  - `tools/drosophila-body/src/muscle.rs` reads the musculoskeletal front-leg model (`musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml` in flygym) and writes a `muscles` block into `body_spec.json`: each muscle's Hill parameters, its tendon length and moment arms r = −dL/dq on the body's own joints (13 samples per DOF over the body's range) and its action at neutral. `body_spec.json` also gains `wing` (span, area, r̂₁, r̂₂, chord strips, hinges), `com_real_mm` and `joint_zero`.
  - The PROTO puts joint zero at the neutral pose (D17) and writes every physical two-DOF joint as two HingeJoints through a light link (D18).
  - `--physical-hinge2` writes those joints as `Hinge2Joint`s instead. They need a Webots with the axis-2 stop fix (cyberbotics/webots#7191; fork `nm-r2027a-acoustics-2` or later). Since M7 this is the default (D57); `--hinge-pairs` writes the hinge pairs, and `--physical-hinge2` is still accepted.
  - `--tethered` (with `--proto-only`) writes the probe variant: a static Robot holds the thorax through a locked hinge, everything else stays dynamic.
- simulation_environment, added in M2 (branch `feat/biomimetic-drosophila`):
  - `webots_world/protos/DrosophilaMelanogaster.proto` and `meshes/drosophila_melanogaster/` are mirrored from aarnn_rust; `scripts/check_aarnn_webots_parity.py` checks the PROTO, the whole mesh tree and `fly_data/mn_joint_map.csv` against aarnn_rust.
  - `webots_world/controllers/nm_api_robot_controller/`:
    - `fly_body.hpp`: the label contract `drosophila_mn_muscles_v1`, the leg, flight and proboscis muscle tables, body selection and the aero switch;
    - `fly_body_tables.hpp`: generated by `scripts/gen_fly_body_tables.py` from `body_spec.json` and the CSV (do not edit);
    - `fly_muscles.hpp`: activation dynamics and Hill-type leg muscles;
    - `fly_wings.hpp`: flight muscles, the stroke envelope and the quasi-steady cycle-averaged wing force;
    - `fly_label_contract.hpp`: output labels from the network document and the spike-to-excitation trace;
    - `fly_body_io.hpp`: the Webots side (torque-mode legs, kinematic wing pose, aerodynamic force at the hinges);
    - `nm_api_robot_controller.cpp` uses them only for the new body; `tests.cpp` holds the unit tests (`make test`).
  - `webots_world/controllers/drosophila_muscle_probe/`: the single-MN probe and the step-cost driver (no network).
- Changed in M1c (branch `feat/fly-m1c` in both repositories):
  - aarnn_rust: the generator writes both sexes (`--sex female|male|both`; default both, female with `--proto-only`): `DrosophilaMelanogaster.proto` with `body_spec.json`, and `DrosophilaMelanogasterMale.proto` with `body_spec_male.json`, sharing the meshes except the `*_male` files. `body_spec.json` gains `gustatory_sites`, `touch_sensors`, `proboscis` (the muscle drive per DOF), `sex` and `length_ratio_to_female`. `proboscis.obj` is replaced by `rostrum`, `haustellum`, `labellum_l` and `labellum_r`.
  - simulation_environment: `fly_proboscis.hpp` (the proboscis MN classes' joint actions and activation), the proboscis and touch-sensor tables in `fly_body_tables.hpp`, the proboscis muscles and the labellum contact accessor in `fly_body_io.hpp`, and the probe's `set=proboscis` and `mode=contact`.
- Changed in M7 (branch `feat/fly-m7-fleet` in both repositories):
  - aarnn_rust: Hinge2 joints by default (D57); both PROTOs and body specs regenerated.
  - simulation_environment:
    - `fly_data/mn_outputs_{banc,malecns}.csv` and `webots_world/configs/drosophila_{banc,malecns}_bio_channel_labels.json`, byte copies of the M4 tables (parity list extended);
    - `scripts/gen_fly_body_tables.py` compiles both MN tables into `kMnOutputs` and each sex's muscle constants into `kMotorBodies` (`fly_body_tables.hpp`);
    - `fly_body.hpp` resolves every `MN:` label through its row (D58); `fly_muscles.hpp`, `fly_proboscis.hpp`, `fly_wings.hpp` and `fly_body_io.hpp` take the sex and the population code;
    - `nm_api_robot_controller.cpp`: `auto` resolves to `drosophila_senses_v1` for the bio body, the label file's contract and regexes are checked at start for `drosophila_senses_v1` bindings, inert MNs are logged once per reason, and `fly_eyes` (D59);
    - the slot 06/09 bindings, grants and capability profiles, `fleet.json.j2`, `shared_fleet_neuroworld.wbt` (the female and male bodies in the orchard), `make_worker_world.py`, `check_shared_world_contract.py` (the fly bindings against their label files) and the probe's `set=labels`.

## Architecture and safety constraints

- **Body.** NeuroMechFly v2 geometry: the simplified meshes, fused per rigid body and thinned by vertex clustering to keep the repository small (82 OBJ files, about 5.4 MB, plus 11 PNG textures, about 2.5 MB). Rigging comes from `rigging.yaml`, colours from `visuals.yaml`. Bristles, leg hairs, claws, pulvilli and all textures are procedural (original work, MIT).
  - Webots-native ENU frame, X forward. No world rotation is needed.
  - Collision uses primitives only (capsules, and spheres at the tarsal tips). Meshes are visual only. Wings and bristles have no boundingObject.
- **Scale.** Geometric scale S = 8 with real (L³) density, and Froude-scaled torques, stiffness and damping (decision D3, from the M1 sweep). ODE at 8 ms is unstable at real scale (about 1 mg).
  - Lengths × S, masses × S³, inertias × S⁵, torques and stiffness × S⁴, damping × S^4.5, speeds ÷ √S. The model's time runs √8 ≈ 2.8× slower than the real fly's.
  - The generator also writes S = 10/12 and the L² density rule (`--scale`, `--mass-rule l2`) for comparison.
- **Joints.** Webots `BallJoint` mis-maps its motor axes when the parent is rotated and ignores initial positions, so no BallJoint is used (decision D5). Webots `Hinge2Joint` applies its axis-2 stops with the wrong sign, so until the fixed Webots runs in the fleet, physical joints use no Hinge2Joint either (D18): a 2-DOF joint is a `HingeJoint` → a light link solid → a `HingeJoint`, and a 3-DOF joint adds one more link and hinge. Joint zero is the neutral pose, because Webots joint springs pull toward position 0 (D17). For each leg:
  - ThC: 3 motors (`thc_yaw`, `thc_pitch` = promotion/remotion, `thc_roll` = rotation), as three hinges in that order through two links;
  - CTr: 2 motors (`ctr_pitch`, `ctr_roll`), two hinges through a link; the trochanter is fused with the femur, as in the NeuroMechFly mesh;
  - FTi: a hinge (`fti`);
  - TiTa: a hinge (`tita`);
  - one passive sprung hinge between tarsomere 1 and the fused tarsomeres 2–5 (`tata`, sensor only), carrying the claws, the pulvilli and the contact sphere.

  Elsewhere:
  - neck: 3 motors, three hinges through two links;
  - abdomen: one pitch motor; flybody's seven abdominal joints are lumped in series (range × 7, stiffness and damping ÷ 7);
  - wings: 3 motors each (stroke, deviation, pitch) on a kinematic chain of physics-less hinges; the wing mass is lumped into the thorax (D2, D6);
  - halteres, antennae and proboscis: rigid visuals; their sensor models come in M3.

  Measured in M1 (Hinge2 joints): 280 joint rows; 298 rows with the motors in position hold and 6 contacts; 252 rows with the motors in torque mode (the M2 muscle mode). With the hinge pairs of D18: 358 joint rows, 376 in position hold, 330 in torque mode. The legacy fly has 444 joint rows.
- **Muscles.**
  - Each MN drives one muscle model.
  - Activation dynamics: rise and decay constants by MN class (slow/tonic SETi, fast/phasic FETi).
  - Force from activation, length and velocity (Hill-type), times a moment arm. Moment arms come from the musculoskeletal model where it covers the joint.
  - The torque is applied with the joint motor in force mode.
  - Passive stiffness and damping per joint are the PROTO's joint springs and dampers (flybody values, Froude-scaled, D9; Hooper et al. 2009 is the check still open). The muscle adds no passive force of its own (D21).
  - No resting tone in the controller (D15): tone comes only from tonic MN firing.
  - Agonists add and antagonists subtract.
  - Direction comes from the anatomical table, which carries the side mirroring. No "u" flip hack.
- **Wings.** Asynchronous power is gated by the power MNs (DLM/DVM) only. DNs reach them through the VNC, never directly (D1, D16).
  - Steering MNs (b1–3, i1–2, iii1, iii3, iii4, hg1–4) set each side's stroke amplitude, deviation, angle of attack and rotation timing.
  - Tension MNs (ps1–2, tp1–2) set frequency (thoracic stiffness).
  - The aerodynamic force is on by default for the new body; `NM_FLY_AERO=0` turns it off for tethered limb probes (D25). Legacy flies never get it.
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
- **M1c – Proboscis, taste sites, male body (after M2; a separate agent).**
  - A jointed proboscis: rostrum, haustellum and two labellar lobes, with motors for the proboscis MN classes of `kProboscisMuscles` (M2) and a labellum contact sensor.
  - Gustatory sensillum sites on the body: tarsal (all six legs, most on the foreleg tarsi), labellar L/I/S types, pharyngeal LSO/VCSO/DCSO, the anterior wing-margin chemosensory bristles and the female ovipositor.
  - Close the remaining M1b visual gaps (traced venation, ocellar triangle, scanned antennae, the wing base).
  - The male body for the second fly (D4): tergites A5–A6 solid black, sex combs on the foreleg first tarsomere and male genitalia, from a male reference.
  - *Check:* the proboscis probe extends and retracts each joint from its MN alone (as the M2 leg probe), and the renders pass the anatomy checklist for both sexes.
- **M3 – Senses.**
  - Proprioceptors, tarsal force and contact, haltere, Johnston's organ and the compound eyes, exposed as `dros_s_*` channels.
  - Each channel names its BANC sensory class (label contract).
  - Taste (extension): gustatory receptor neuron (GRN) classes per sensillum: sugar (Gr5a/Gr64f), bitter (Gr66a/Gr33a), water (ppk28), low and high salt (Ir76b/Ir56b), high salt (ppk23/ppk7), and pheromone (ppk23, tarsal; matters for the male). Each class is bound to its BANC/FlyWire annotation. The input is contact × the touched surface's substance table, through each class's concentration dose–response. BANC has the labellar GRNs (232 bristle and 61 taste-peg GRNs) and the leg GRNs (front 288, mid 220, hind 261). The classes, sites and gaps are in the taste/feeding research note, `docs/research/drosophila-taste-feeding-2026-12-14.md` and its tables.
  - Olfaction (extension): antennal and maxillary-palp olfactory receptor neurons for food odours (Or42b, Or92a, Or59b), CO2 (Gr21a/Gr63a) and humidity.
  - *Check:* a probe reads every channel and confirms that deflecting a joint or loading a foot changes only the matching channels; touching a substance changes only the matching GRN classes at that site.
- **M3b – Biomimetic arena.**
  - An open flight volume with textured walls and floor; walking surfaces, perches and leaves.
  - Fruit slices and droplets (sugar, yeast/protein, water, bitter) with substance tables that deplete as the fly feeds.
  - Odour plumes carried by airflow; a day/night light cycle.
  - Feeding: the proboscis extension response (PER), labellar contact, cibarial pumping by the pump MNs, crop and haemolymph sugar, then internal state through the neuromodulators. The AKH cells, the gut and the crop lie outside the connectome volume, so crop and haemolymph state are a body model, documented as such.
  - Innate behaviour only from connectome pathways. No controller-side need → approach: needs are learned, and energy gain is the teacher.
  - M7 reuses `nm_ecology_supervisor` and the orchard habitats.
  - *Check:* the arena runs the probe fly for an hour with the substance tables depleting only through contact and pumping MN activity.
- **M4 – Connectome I/O re-import.**
  - The builder selects MN outputs per muscle and direction, sensory inputs per device class, and keeps DN→VNC→MN edges.
  - It writes `network_drosophila_banc_bio.json` (BANC, brain and VNC).
  - The second fly imports the male CNS connectome v1.0 (whole CNS, D4) into `network_drosophila_malecns_bio.json`. Its R1–R6 photoreceptors are largely missing and are completed by type from the column structure, documented as reconstruction, not connectome (see Risks).
  - Taste and feeding (extension): import the leg GRNs into the VNC, the labellar and pharyngeal GRNs into the SEZ, ORNs → projection neurons, the proboscis MNs, and the sugar GRN → MN9 PER pathway. By BANC type the pathway is: sugar GRN → G2N-1 (CB0616), Clavicle (ANXXX462a), Zorro (CB0192), FMIn (CB0366), Usnea (CB0008), Phantom (CB0062), Fudog (DNg67), Rattle (CB0499) → Fdg (CB0038) → Roundup (CB0553), Rounddown (DNge080), Roundtree (CB0493) → MN9. Leg sugar input stays 94 % in the VNC, onto ascending neurons (AN13B002 → the PER second-order types). Report the retention of each of these paths.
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
  - Taste and feeding (extension), each against GRN-ablation and shuffled controls:
    - tarsal sugar → stop and PER;
    - bitter → PER suppressed, then avoidance;
    - the PER threshold is lower when starved than when fed;
    - odour-guided approach;
    - the full sequence: walk or fly → land on fruit → taste → PER → ingest.
  - *Check:* metrics and video, against the same body with shuffled I/O labels.
- **M5b – Flight proof (after M3 and M4).**
  - Take-off from standing through a DN pathway, e.g. the giant fibre DNp01 → the TTM MN → the tergotrochanteral (jump) muscle on the middle legs. The body needs the TTM on the mid-leg CTr; the musculoskeletal model has no T2 muscles, so its geometry is an estimate.
  - Sustained free flight with no altitude controller: proposed ≥ 10 s of real-fly time (28 s model time) and ≥ 100 real mm of travel (about 40 body lengths), owner to confirm.
  - Landing; M5b ends with landing on food.
  - Controls: power MNs silenced → no flight; haltere afferents ablated → crash; shuffled labels → fail.
  - Risk: the 32 ms agent step is about 11 real-fly ms after the √8 stretch, slower than the 3–5 ms haltere reflex (see Risks). A cadence change needs the owner's approval.
  - *Check:* video and trajectories for the flight and the three controls.
- **M6 – Pace in the distributed world.** Two flies in the soak topology. *Check:* the per-worker cost of one fly is ≤ 32 ms per agent step on qc03 and on sm01, and handoffs between amd64 and arm64 work (see the swap OOM finding under Risks).
- **M7 – Fleet switch (owner approval).**
  - Code (this plan, PRs with green CI, not merged; simulation_environment #23): the MN decoder `drosophila_mn_muscles_v1` over the networks' own labels, the per-sex muscle layer, the slot 06/09 bindings, the Hinge2 default and the bodies in the fleet world (M7 results).
  - Deploy (the owner): archive the current fly networks and snapshots, stage the new networks, deploy the PROTOs, controllers and bindings through Ansible, and release the slots from `held_back` one at a time.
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
- [x] 2026-12-14: Owner decisions recorded: D2 approved, D15 approved, D4 resolved to (c) (male CNS v1.0 for the second fly).
- [x] 2026-12-14 09:45–10:58Z: M2 muscle layer. aarnn_rust: `muscle.rs` (musculoskeletal parameters and moment arms into `body_spec.json`), the wing geometry, `--tethered`. simulation_environment: the PROTO and meshes mirrored (parity script extended), `fly_body.hpp`, the generated `fly_body_tables.hpp`, `fly_muscles.hpp`, `fly_wings.hpp`, `fly_label_contract.hpp`, `fly_body_io.hpp`, the `nm_api_robot_controller` wiring and `drosophila_muscle_probe`.
- [x] 2026-12-14 10:54Z: Tethered-flight force check: hover lift 0.92 body weights, steering signs as in flies (M2 results).
- [x] 2026-12-14 11:00Z: First tethered single-MN probe. The passive joints drifted, the CTr roll joints flipped to about π, the FETi moved the FTi the wrong way and the SETi did not move it.
- [x] 2026-12-14 11:05–11:15Z: Cause 1: Webots joint springs pull toward position 0, which was the rig's zero, not the neutral pose, so the passive legs relaxed onto their stops (the FTi lay on its extension stop: hence the "wrong-way" FETi and the motionless SETi). Joint zero is now the neutral pose (D17). Rerun: the passive pose holds within 0.02 rad over 6 s; FETi and SETi extend the FTi.
- [x] 2026-12-14 11:15–11:23Z: Cause 2: Hinge2Joint axis-2 stops act with the wrong sign. A joint pushed past one runs away (e-fold 0.04 s, the stop ERP over the step) and parks near π. Mirrored stop values do not help: the joint then runs away at the true bound. Physical 2-DOF joints are now hinge pairs (D18).
- [x] 2026-12-14 11:25–11:29Z: Final tethered probe (8 s warm-up; per MN 3 s on, 12 s recovery). Table in M2 results.
- [x] 2026-12-14 11:30–11:45Z: Step cost (Hinge2 body vs hinge pairs, silent and with muscles) and the M1 standing checks on the revised PROTO; the proboscis MN table from the taste/feeding evidence record; unit tests (847 checks).
- [x] 2026-12-14 11:52Z: ExecPlan updated (owner decisions, M1c, M3/M3b/M4/M5 extensions, M5b, risks, M2 results); M2 committed in aarnn_rust and simulation_environment, not pushed.
- [x] M2, on the laptop. **Not done:** the soak-class cost measurement (M6), a Webots run of free flight (needs power MNs, M4), and the owner's calls on D18's cost and on the ambiguous MNs (M2 results).
- [x] 2026-12-14: Owner chose the D18 option "fix it in the Webots fork and open the upstream PR".
- [x] 2026-12-14 12:00–13:00Z: Root cause found in Webots' copy of ODE, fixed and tested (Surprises; D18). Upstream pull request cyberbotics/webots#7191 and fork PR neuralmimicry/webots#5. The generator gained `--physical-hinge2`.
- [x] 2026-12-14 13:30–13:50Z: Hinge2 body re-measured on the laptop with the fixed `libode.so` mounted into the soak image (M2 results, "Hinge2 with the axis-2 stop fix").
- [x] Make `--physical-hinge2` the default and regenerate the committed PROTO once a fork release with the fix (`nm-r2027a-acoustics-2`) is the Webots the fly runs on. Done in M7 (2026-12-15, D57): the fleet image runs `nm-r2027a-acoustics-3` (simulation_environment #21).
- [x] 2026-12-14 13:43–14:14Z: M1c survey: the taste/feeding evidence record, flybody's proboscis joints (rostrum, haustellum abduction and flexion, labrum left/right), the NeuroMechFly head-part meshes (the haustellum mesh is a midline fin with no shaft volume), McKellar et al. 2020 joint angles, gustatory sensillum counts.
- [x] 2026-12-14 14:14–14:38Z: Generator: the jointed proboscis (D26–D28), gustatory sites (D29), the male variant and `--sex` (D30), traced venation, the ocellar triangle and the scanned funiculus (D31), TouchSensor and site nodes in the PROTO; 7 unit tests; clippy clean. Outputs that M1c does not change are byte-identical; total mass and stand height are unchanged.
- [x] 2026-12-14 14:38–14:42Z: First renders of both sexes; the ocellar triangle was too large and too dark and was reduced.
- [x] 2026-12-14 14:42–14:47Z: simulation_environment: both PROTOs and the meshes mirrored (parity list extended), the proboscis and touch tables in `fly_body_tables.hpp`, `fly_proboscis.hpp`, the FlyBioBody wiring, and the probe's `set=proboscis` and `mode=contact`; 1039 unit checks (M2: 847).
- [x] 2026-12-14 14:48–14:51Z: Step cost of the M2 and M1c bodies, silent torque mode, two alternating rounds in one session.
- [x] 2026-12-14 14:51–14:56Z: Contacts of the silent body (it now rests on the rostrum, Surprises); standing PD test of both sexes.
- [x] 2026-12-14 14:56–14:58Z: Tethered proboscis single-MN probe.
- [x] 2026-12-14 14:59–15:20Z: Labellum contact test. The first version's force-3d TouchSensors read zero while the lobes lay on the block (supervisor contact points showed the touch). Webots measures force only through a TouchSensor's fixed joint to its parent, and a lobe is a hinge endPoint, so the lobes are now bumper TouchSensors (D32). Rerun: contact with a surface, none without.
- [x] 2026-12-14 15:20–15:28Z: Final renders: both sexes, the proboscis in McKellar's feeding pose, and the male sex comb.
- [x] 2026-12-14 15:34–15:45Z: D33 (coordinator, under the owner's rule to take the option closest to biomimicry): the rostrum and haustellum retraction stops moved 0.10 rad down; both PROTOs regenerated and mirrored, parity, unit tests, the proboscis probe and the standing PD test of both sexes rerun.
- [x] M1c, on the laptop. **Not done:** the male controller tables (M4), the wing base (M5b), labellum force sensing (M3 if needed), the soak-host cost (M6) and the owner's review of the renders.
- [x] 2026-12-14 (to 22:39Z): M3 sensory channel table. `docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv` (322 groups, 4828 channels, contract `drosophila_senses_v1`; naming rule in that folder's README) and `ommatidia_types.csv` (pale/yellow type of the 721 NeuroMechFly ommatidia), from BANC v888 (qc01, read-only), the male CNS v1.0 segment properties and the taste/feeding record. Commit 31144050e21daaf19bceea46abd7f41c4589a68d.
- [x] 2026-12-14 22:39–23:11Z: The table is authoritative from here on. One later change: the `response` text of the 24 `ppk23` and `ppk23_ppk25` rows now names Thistle et al. 2012's M cells (ppk23⁺ ppk25⁻, 7-tricosene) and F cells (ppk23⁺ ppk25⁺, 7,11-heptacosadiene); the commit had the two names swapped (the taste record has them right). Every other column, the labels and the counts are unchanged; the M4 import (aarnn_rust #146) does not read `response`.
- [x] 2026-12-14 22:39–23:11Z: aarnn_rust generator: the eye cameras and ommatidium axes (D46), the cuticle substance table in the PROTO `description` field (D45), the `eyes`, `cuticle` and `senses` blocks in `body_spec.json`, `DEF <NAME>_VIS` on visual transforms (so the eyes can hide them). simulation_environment: the PROTOs, meshes and table mirrored (parity list extended), `fly_sense_tables.hpp` generated from `body_spec.json` and the CSV, `fly_senses.hpp` (the afferent models, Webots-free), `fly_senses_io.hpp` (the physical state from Webots: joints, contacts and substances, motion, flight, chemistry, eyes), the controller wiring behind the opt-in contract (D44), and unit tests (22380 checks).
- [x] 2026-12-14 23:18–23:59Z: Senses probe (`drosophila_muscle_probe mode=senses`, tethered). The first run showed three faults, all fixed: contact ids could not be matched to body parts (Webots refuses `getId()` on a PROTO's internal nodes; parts are now matched by node through `getFromId`); the unlit floor rendered white, so the eyes saw the legs move (the probe world now has a dark floor and no lights); and the probe's sugar block was compared with a dry block, so the hygroreceptors changed too (each tastant is now compared with its solvent). The abdomen hangs on its ventral stop at rest, so the abdominal probe lifts it (Surprises). At rest the head capsule meets a surface before the labellum, so the labellar trials hold the proboscis extended with probe torques.
- [x] 2026-12-15 00:00–00:35Z: Labellar trials reworked. The block is aimed at the centres of the lobes' capsule colliders (the lobe origins lie off the colliders); the proboscis is extended by probe torques for 1 s and then clamped there by position control (the probe's `set_probe_hold`; a stiff explicit PD at the 8 ms step blew up on these light segments, and so did clamping the lobes and the neck as well); the mechanical null runs first. The joint trials wait 12 s between stimuli (a stray from the previous stimulus was still relaxing).
- [x] 2026-12-15 00:20–00:50Z: Selector fixes from the M4 import's reports (coordinator relay): 52 rows of `sensory_channels.csv` changed (list and reasons in D50). With them the BANC import leaves only the two documented-absent middle-leg `tbt` groups without afferents and the male CNS import only the nine documented-absent groups. M3's decisions renumbered D44–D50 (M4, aarnn_rust #146, uses D34–D43).
- [x] 2026-12-15 00:50–01:07Z: Supervisor pose tracking. `fly_senses_io.hpp` had read the thorax, head, rostrum and abdomen with untracked `getPosition`, `getOrientation` and `getVelocity`, each a round trip to Webots. They now come from `enablePoseTracking` and `getPose`, with the thorax angular velocity from the rotation between two steps and the head velocity by difference (a debug build compared these with the supervisor's velocities: the same to 4 significant figures). Step-cost rounds 1–2.
- [x] 2026-12-15 01:07–01:31Z: Step-cost rounds 3–4, with an A/B against the build before pose tracking. Another agent's benchmark (up to 9 of the 16 cores, in bursts) overlapped most runs. A load monitor now marks such runs, and they are not used.
- [x] 2026-12-15 01:30–01:36Z: Probe and controller rebuilt (line wrapping only), the controller compiled, `make test` (22380 checks), parity, and the senses probes of both sexes rerun with the pose-tracking build. Their output is byte-identical to the runs before it.
- [x] 2026-12-15 01:46–02:01Z: Step-cost rounds 5–6 on a quiet laptop (no other heavy job; load 3.7). These are the M3 cost figures (M3 results).
- [x] 2026-12-15 02:10–03:00Z: Fixes from an independent review of simulation_environment #22 and aarnn_rust #148 (coordinator relay), listed in D56: the right Johnston's organ's zones C and E were swapped (axial instead of polar mirror), the TiTa sign was reversed, the male was sensed with the female's joints, weight and head size, the pharynx could taste the other lobe, the terminalia zone was a fixed 1 mm, inputs were parsed silently, the club neurons lacked the tarsal-vibration term, the tegula read a power flag instead of the wing pose, and the photoreceptors burst at start. No label, count or order changed, and `sensory_channels.csv` is unchanged. `make test` 22890 checks, with new tests for each fix; reverting the JO, TiTa, male-joint, ingestion, photoreceptor start-up or club fix makes its test fail (checked one at a time). Senses probes of both sexes rerun (`senses_f13.log`, `senses_m10.log`): each stimulus still changes only its own channels.
- [x] M3, on the laptop. **Not done:**
  - the soak-host cost, the eyes in particular (M6);
  - wing-margin taste, the sound field for Johnston's organ and the humidity field (M3b);
  - abdominal tone (M4/M5);
  - the owner calls in the M3 results.

- [x] 2026-12-14 (evening): M4 data, read-only from the qc01 archive to `~/.cache/aarnn-assets/connectomes/` (0.98 GB, checksums verified): BANC v888 meta and edge list; male CNS v1.0 annotations, transmitters and the significant-only weights (the full 1.05 GB weights table was not copied). Importer modules `dataset.rs` (both releases into one neuron/edge model), `fly_motor.rs` (MN → muscle, action, DOFs, model units, class), `bio.rs` and the `inspect` subcommand.
- [x] 2026-12-14 22:45Z: M3 contract fetched (`feat/fly-m3-senses` 31144050, `sensory_channels.csv`); inputs rewired to one node per channel (`channels.rs`, D39).
- [x] 2026-12-14 22:50–23:05Z: Size benchmarks of the dense runner (8,175 / 12,175 / 15,996 hidden cells); the 16,000-cell VNC core is killed at 8 GB (D35).
- [x] 2026-12-14 23:00–23:15Z: Fill sweep (VNC/brain splits, premotor-first tiers, edge threshold 3 vs 5); premotor-first 6,000/2,000/2,669 chosen (D35, D40).
- [x] 2026-12-14 23:05–23:20Z: BANC growth run (900 steps: 5 spawns, 3 committed newborns); male CNS import with the BANC cross-reference for brain MNs (D42).
- [x] 2026-12-14 23:20Z: Final networks `network_drosophila_banc_bio.json` and `network_drosophila_malecns_bio.json`, reports and tables.
- [x] 2026-12-14 23:21–23:30Z: Final runner benches of both networks, growth on (M4 results).
- [x] 2026-12-14 23:40Z: Male CNS R1–R6 completion table (D43).
- [x] 2026-12-15 00:00–01:45Z: Review fixes of PR #146. Runner maintenance: the Dale pass and row scaling are off (D51), plasticity is off on the imported synapses (D54) and bouton-based neuron removal is off (D55); `runner_step_bench --sign-check` proves the imported synapses unchanged after 900 steps and over a compressed developmental schedule. MN muscle side from the exit nerve, BANC laterality for the male CNS, else unresolved (D52). PSI is a hidden cell (D53). Pathway metrics count only edges the network holds. Channel entries whose afferents cancel are dropped. The global centroid is summed in sorted class order; the unreachable `thoracic_leg` branch is gone. Both networks regenerated.
- [x] 2026-12-15 02:05–02:35Z: Merged M3 (`feat/fly-m3-senses` 726ba7d1, PR #148); the M4 review decisions renumbered D51–D55 after M3's D44–D50. Both networks regenerated from M3's corrected table (D50); coverage, device checks and sign checks rerun (M4 results). The R1–R6 tables do not read the sensory table and are unchanged.
- [x] M4, on the laptop. **Not done:** vision (D37: needs the sparse backend with AARNN dynamics), the controller's `drosophila_mn_muscles_v1` decoder and slot change (M7, simulation_environment), the neck and abdominal direction tables, the weight-scale calibration (M5) and the soak-host step time (M6). The M3 male-CNS selector fixes came with M3's D50 (merged 15 December, networks regenerated).
- [x] 2026-12-15 (from 02:40Z): M7 code, on the coordinator's brief after the owner chose "M7 first". simulation_environment branch `feat/fly-m7-fleet` from main 0c420ac (SE #22 merged; PR simulation_environment #23); aarnn_rust branch `feat/fly-m7-fleet` from `feat/fly-m3-senses` with the M4 branch merged (b8ab239f), to be rebased on main once #148 merges.
- [x] 2026-12-15: the MN decoder `drosophila_mn_muscles_v1` over the M4 tables, the population code and the per-sex muscle layer (D58); unit tests (194,826 checks) and nine decoder mutants, each caught. The first mutant run let "proboscis pool ignored" survive (the tests checked the pool size, not its use); a test that each MN3 pool of 2 or 3 MNs gives the class's full drive now catches it.
- [x] 2026-12-15: slot 06/09 bindings, grants, capability profiles, `fleet.json.j2`, the world, the contract and parity checks (D59); Hinge2 default and both PROTOs regenerated (D57).
- [x] 2026-12-15 03:43–03:56Z: decoder probes of both sexes (M7 results). The first runs used the probe's default 6 s recovery (M2 used 12 s) and flagged the previous group's still-relaxing joint, and the male's tethered PROTO was written under a doubled name (`--proto-name` already gains `Male`); with 12 s recovery, the PROTO regenerated and the decoder's muscle torques recorded, every group passes.
- [x] 2026-12-15 03:57–04:05Z: step cost, two alternating rounds of eight runs (M7 results). Both male decoder runs ended with a NaN body.
- [x] 2026-12-15 04:07–05:20Z: the male NaN, isolated (M7 results). It is the male body, not M7's code: with every muscle torque masked to zero the passive male goes NaN after 2–25 s in 5 of 5 starts, with Hinge2 or hinge pairs alike; the female passes 5 of 5. **Not fixed.** Slot 09 stays in `held_back` until it is. (Fixed in the engine: next entry.)
- [x] 2026-12-15 (to 05:50Z): the male NaN root-caused and fixed in the engine (M7 results, D60). ODE's LCP solver lost every digit of its factorization when a row left the active set, for bodies this light. Fix and regression test in the Webots fork: neuralmimicry/webots#8 (`fix/ode-ldlt-remove-conditioning` ca929d18; trace branch `diag/ode-nan-trace` f576ff8d). With the fixed libode the male and the female each pass 5 of 5 passive starts, the female at the male's size passes, and both sexes' decoder runs finish without a NaN. Release and pin are the coordinator's. The revert of slot 09's dphys drop is staged in simulation_environment `feat/fly-m7-slot09-return` (f2a08b2), to land with that pin.

- [x] 2026-12-15 08:20–08:33Z: M6 kit, on the coordinator's brief. A project from simulation_environment main 944def7e (both PROTOs, the network label files, the `fly_probe` timing supervisor). The fleet controller is copied from the acoustics-4 worker image into the project at the start of each run, as the deployment does. A stub AARNN API runs inside the container on 127.0.0.1. The probe was built on the laptop in the amd64 devel image under MemoryMax, for the PD stand on sm01 only. Images: dphys-images run 49493420308 from 944def7e (swarmhpc #421 pins them). Laptop smoke runs.
- [x] 2026-12-15 08:33–09:13Z: step cost on qc03 (arm64) and sm01 (amd64), one run at a time per host, two rounds of each variant (M6 results). Then an eyes-on round with `LP_NUM_THREADS` 1 and 2, a 64 ms eye-period round, and two reruns on a 48 m floor. The reruns were needed because the female flew off the 4.8 m floor in two qc03 runs.
- [x] 2026-12-15 09:15Z: cross-arch handoff, first attempt. w1 on qc03 died 10 s after start and never joined. qc03 has no user lingering, so the systemd user manager stops about 10 s after the last ssh session ends, and the rootless container stops with it. w0 had removed the fly at start, because the config gives it to w1, so nobody held it.
- [x] 2026-12-15 09:18–09:22Z: second attempt, with w1 run in the foreground of an open ssh session. Four cross-arch handoffs, each one clean (M6 results).
- [x] 2026-12-15 09:25Z: eye-sampling check of the pixels each ommatidium pools, at the current and lower render resolutions (M6 results).
- [x] M6, on qc03 and sm01, not the soak topology. **Not done:**
  - two flies in the soak world (needs the soak deployment, the ecology supervisor and the orchard);
  - the PD stand on qc03 (no arm64 build of the probe; skipped by the coordinator).
  **Owner call:** the eyes (M6 results).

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

### M2 results (2026-12-14, laptop)

Setup as for M1: Webots R2027a in the soak image (2 CPUs, 3 GB, no network), `basicTimeStep` 8, laptop load average 5.8–6.6. Controllers were built in the CI build image against the R2027a controller library.

**Leg muscle parameters.** Each leg MN drives a Hill-type unit with the parameters of the musculoskeletal front-leg model (Özdil et al. 2026, ICLR, arXiv 2509.06426; flygym `musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml`, Apache-2.0): peak force F0, length range, optimal length L0, vmax 10 L0/s (÷ √8 in the model), and MuJoCo's force–length and force–velocity curves (lmin 0, lmax 2, fvmax 1.4). Moment arms are r = −dL/dq from the tendon via points by forward kinematics in the body's own joint coordinates; the model's trochanter yaw, which the body lacks, is held at 0. Torque = share × F0 × a × FL × FV × r, × S⁴ into the model, applied with the motor in torque mode. The model's passive muscle force is not applied (D21).

| BANC peripheral target | muscle unit | F0 (µN) | L0 (mm) | r at neutral (mm) | action at neutral | share per MN |
|---|---|---|---|---|---|---|
| tibia extensor | LFTibia_extensor_93932 | 303.9 | 0.087 | FTi −0.0345 | FTi extension | SETi 0.1, FETi 0.9 (D20) |
| trochanter extensor | LFF_trochanter_extensor | 40.6 | 0.127 | CTr pitch +0.014, roll −0.006 | CTr extension (femur depression) | 1/2 |
| sternotrochanter extensor | sterno-tergo-trochanter extensor a + b | 159.2 + 124.3 | 0.073, 0.137 | pitch +0.028, +0.025; roll +0.013, +0.022 | CTr extension | 1/2, both heads |
| sternal anterior rotator | LFC_sternal_anterior_rotator | 10.6 | 0.050 | ThC yaw −0.079, pitch −0.011, roll −0.017 | coxa tip mostly medial, slightly anterior and up | 1/2 (count unknown) |
| pleural remotor and abductor | LFC_pleural_remotor_and_abductor | 28.7 | 0.086 | ThC pitch +0.044, yaw +0.039 | coxa tip posterior and lateral | 1/2 (count unknown) |

The model's other ten units (tergopleural promotors a and b, pleural promotor, sternal posterior rotator, sternal adductor, trochanter flexors a and b, accessory trochanter flexor, tibia flexor) are in the tables without an MN; M4 adds their MNs. Middle and hind legs reuse the front-leg geometry relative to their own neutral pose (D19).

Activation is first order and exact for a piecewise-constant excitation. Real-fly constants, × √8 in the model (D3):

| unit class | τ_act | τ_deact | source |
|---|---|---|---|
| fast and intermediate (FETi, most leg MNs; wing steering and tension) | 12.3 ms | 49 ms | half-maximal force 8.5 ms after a spike (Azevedo et al. 2020 eLife, Fig. 4H); deactivation 4 × activation (the Millard et al. 2013 ratio; no Drosophila value) |
| slow (SETi) | 170 ms | 35 ms | Azevedo et al. 2020 (no force peak within 500 ms of a rate step; about 100 ms to the full effect of hyperpolarisation); Harischandra et al. 2019 (locust SETi) |
| flight power (DLM, DVM) | 0.44 s | 1.79 s | Gordon & Dickinson 2006 PNAS |

The musculoskeletal model's own activation constants (0.1 and 0.4 ms) are not used: they are 100× MuJoCo's default and not physiological. Spikes become excitation through a leaky trace per output (+1 per spike, τ 600 ms model time, capped at 3; excitation = trace / 3, D22).

**Flight muscle classes.** All 18 flight MN classes are wired; those with no MN in the current network are silent until M4. Effects at full activation (deg, or fraction of the wingbeat frequency); tonic classes sit at 0.5 at hover.

| class | group | amplitude ventral / dorsal | deviation ventral / dorsal | AoA down / up | other | source and confidence |
|---|---|---|---|---|---|---|
| DLM, DVM | power | – | – | – | flight on at power ≥ 0.05, off below 0.03; f·Φ ∝ P^(1/3); hover excitation 0.25 | Gordon & Dickinson 2006 PNAS; power law verified, DLM/DVM split not modelled |
| b1 (tonic) | steering | +8 / 0 | +2 / 0 | – | rotation advanced 0.02 cycle | Tu & Dickinson 1996; Melis 2023 thesis; sign verified |
| b2 | steering | +15 / 0 | +3 / 0 | – | rotation +0.02 | Heide & Götz 1996; Lindsay et al. 2017 (outer wing of a turn); sign verified |
| b3 (tonic) | steering | −4 / −4 | −2 / −2 | +5 / 0 | – | Melis 2023; Cheong et al.; model inference |
| i1 | steering | −10 / 0 | – | – | – | Balint & Dickinson 2001; Lindsay et al. 2017 (inner wing); sign verified |
| i2 (tonic) | steering | −2 / −2 | −3 / 0 | – | – | Melis 2023; Lindsay et al. 2017; model inference, CSV sign "check" |
| iii1 | steering | – | 0 / −3 | – | also wing folding | Lindsay et al. 2017; Melis 2023; few data |
| iii3 (tonic) | steering | +6 / 0 | +2 / 0 | – | rotation +0.02 | Lindsay et al. 2017 supplement; sign verified |
| iii4 | steering | +4 / +4 | +2 / +2 | – | – | Melis 2023 (as "iii2"); Lindsay et al. 2017; model inference |
| hg1 (iv1) | steering | −4 / −4 | −2 / −2 | +3 / +3 | – | Melis 2023; Lindsay et al. 2017; model inference |
| hg2 (iv2) | steering | −2 / −2 | −1 / −1 | +2 / +2 | – | Melis 2023; model inference |
| hg3 (iv3) | steering | +10 / 0 | +3 / 0 | 0 / −5 | rotation +0.03 | Melis 2023; Lindsay et al. 2017; model inference |
| hg4 (iv4, tonic) | steering | −4 / −2 | – | – | – | Lindsay et al. 2017 supplement; **conflict**: Melis 2023 has the opposite sign |
| ps1 (PSn_u, MNwm36) | tension | – | – | – | frequency +8 % | Nachtigall & Wilson 1967 (Calliphora); Dickinson & Tu 1997; unverified for Drosophila |
| ps2, tp1, tp2 | tension | – | – | – | frequency +5 %, +4 %, +4 % | as ps1; Dickinson & Tu 1997; sign unverified |

**Proboscis MN classes** (wired, silent until M1c gives the joints and M4 imports the MNs), from the taste/feeding evidence record (`docs/research/drosophila-taste-feeding-2026-12-14/proboscis_mn.csv`; McKellar et al. 2020 eLife, Schwarz et al. 2017 eLife, Gordon & Scott 2009, Shiu et al. 2024 Nature, BANC v888): MN1 (rostrum retraction, haustellum flexion), MN2D (BANC MN2Da/b), MN2V, MN3 (L, M; haustellum flexion), MN4 (a, b; haustellum extension), MN5, MN6 (labellar extension), MN7 (labellar abduction), MN8, MN9 (rostrum protraction: PER), MN10, MN11D, MN11V, MN12D (cibarial pump), MN12V, MN13 (salivary), MNx01–05 and the crop entry muscle. The sources disagree on MN2 (McKellar: accessory rostrum retraction; Schwarz: haustellum extension) and on labellar opening (McKellar: MN7; Schwarz: MN8, no role for MN7); MN4's haustellum extension is MN2's in Schwarz. These carry the `PROBOSCIS_SOURCE_CONFLICT` flag. MN12V has no BANC neuron.

**Tethered single-MN probe.** The tethered variant (thorax held by a locked hinge, D23), `NM_FLY_AERO=0`, each of the 21 MNs alone at excitation 1 for 3 s, then 12 s of recovery, after a silent slot. The noise floor (silent slot) is 0.0047 rad; a joint has moved if it changes by more than max(0.01 rad, 5 × its noise). No step hit a motor torque limit. Deflection: joint-angle change at the end of the window against the 0.5 s before it. Anatomy: from the PROTO's DEF nodes, CTr and FTi interior angles (+ = opening), and the coxa tip (femur origin) in real mm, x anterior, y left.

| MN | BANC type | leg | documented action | mapped joint (rad) | anatomy | off-target max, same leg / other legs | result |
|---|---|---|---|---|---|---|---|
| 005 | tibia_extensor_SETi | lh | FTi extension | fti −0.534 | FTi +0.53 | 0.007 / < 0.001 | pass |
| 039 | tibia_extensor_SETi | rm | FTi extension | fti −0.534 | FTi +0.53 | 0.006 / 0.001 | pass |
| 047 | tibia_extensor_SETi | rh | FTi extension | fti −0.534 | FTi +0.53 | 0.007 / 0.001 | pass |
| 012 | tibia_extensor_FETi | rf | FTi extension | fti −0.729 | FTi +0.73 | 0.006 / < 0.001 | pass |
| 014 | tibia_extensor_FETi | rh | FTi extension | fti −0.731 | FTi +0.73 | 0.011 / 0.002 | pass |
| 015 | tibia_extensor_FETi | lh | FTi extension | fti −0.731 | FTi +0.73 | 0.011 / < 0.001 | pass |
| 013 | trochanter_extensor | lf | CTr extension | ctr_pitch +0.164, ctr_roll −0.055 (at its stop) | CTr +0.16 | 0.002 / < 0.001 | pass |
| 020 | trochanter_extensor | rf | CTr extension | ctr_pitch +0.164, ctr_roll −0.055 | CTr +0.16 | 0.002 / < 0.001 | pass |
| 021 | sternotrochanter_extensor_MesoLN_dorsal_3 | lm | CTr extension | ctr_pitch +1.145 (to its stop), ctr_roll +0.672 | CTr +1.14 | 0.027 (fti) / 0.002 | pass, passive coupling |
| 030 | sternotrochanter_extensor | rf | CTr extension | ctr_pitch +1.147, ctr_roll +0.670 | CTr +1.15 | 0.020 (fti, ThC) / < 0.001 | pass, passive coupling; MANC type conflict |
| 040 | sternotrochanter_extensor | lf | CTr extension | ctr_pitch +1.147, ctr_roll +0.670 | CTr +1.15 | 0.020 (fti, ThC) / < 0.001 | pass, passive coupling |
| 037 | sternal_anterior_rotator_miller_31 | rf | ThC anterior rotation | thc_yaw −0.123, pitch −0.020, roll −0.026 | tip +0.008 x, 0.040 medial, +0.013 z | 0.001 / < 0.001 | ambiguous direction; L/R type conflict |
| 041 | sternal_anterior_rotator | lf | ThC anterior rotation | thc_yaw −0.124, pitch −0.020, roll −0.026 | tip +0.008 x, 0.040 medial, +0.013 z | 0.011 / < 0.001 | ambiguous direction; L/R type conflict |
| 043 | sternal_anterior_rotator | lf | ThC anterior rotation | thc_yaw −0.123, pitch −0.020, roll −0.026 | as 041 | 0.001 / 0.003 | ambiguous direction; L/R type conflict |
| 046 | sternal_anterior_rotator_MesoLN_ventral_2 | lm | ThC anterior rotation | thc_yaw −0.106, pitch −0.016, roll −0.023 | tip +0.003 x, 0.018 medial, +0.005 z | 0.002 / 0.001 | ambiguous direction |
| 042 | pleural_remotor_and_abductor_miller_29 | rf | ThC remotion and abduction | thc_pitch +0.339, thc_yaw +0.290 | tip 0.101 posterior, 0.099 lateral, +0.054 z | 0.004 / 0.001 | pass |
| 007, 033 | PS1, PSn_u (as ps1) | right, left wing | wing tension (frequency) | no joint moves | – | ≤ 0.011 (recovery tail) | pass: no power MN, flight motor off |
| 023, 036 | i2 | right, left wing | steering | no joint moves | – | ≤ 0.011 | pass; i2 sign flagged "check" in the CSV |
| 026 | b2 | right wing | steering | no joint moves | – | < 0.001 | pass |

All 16 leg MNs move their mapped joint in the documented direction, and off-target joints stay under the noise threshold except for the passive reaction to a full-range CTr swing (the sternotrochanter extensors drive the femur onto its stop; the FTi and ThC answer with ≤ 0.027 rad, 2.4 % of the driven deflection). The wing MNs move nothing: without a power MN the flight motor stays off and the wings stay folded, as in a fly whose DLM and DVM are silent.

Ambiguous MNs, for M4 and the owner:
- Sternal anterior rotator (037, 041, 043, 046): the model's moment arm is mostly on ThC yaw, and the coxa tip moves medially (0.04 mm) with only 0.008 mm anterior. "Anterior rotation" (Miller 1950) is a rotation about the coxa's long axis; the model puts it on yaw rather than on the body's `thc_roll`. The direction is only weakly supported. 037 is also typed differently from its left partner in BANC.
- 030 sternotrochanter extensor: its MANC type conflicts with the BANC type; it is mapped by the BANC peripheral target.
- i2 (023, 036): the CSV marks the sign "check"; the table uses the literature sign (tonic; lowers amplitude and ventral deviation).
- PSn_u (033) is taken as ps1 (MANC names the ps1 MN PSn_u, MNwm36).
- hg4 (no MN yet): sign conflict between Lindsay et al. 2017 and Melis 2023.
- Third axillary naming: Drosophila has iii1, iii3 and iii4 (no iii2); Melis 2023 calls iii4 "iii2".

**Tethered-flight force check** (cycle-averaged, no Webots run: the network has no power MN yet).
- Kinematics: free hover of Fry et al. 2005 (218 Hz, stroke amplitude 140°, downstroke 53.8 % of the cycle), mid-stroke angle of attack 45° (assumed), stroke plane 45° to the robot frame, mean stroke trimmed to 2.0° for zero pitch moment about the centre of mass. Wing: the NeuroMechFly outline (R 2.30 mm, area 1.89 mm², r̂₂ 0.561), 16 chord strips, 32 phases.
- Coefficients: quasi-steady translational lift and drag from the robotic-fly fits (Dickinson, Lehmann & Sane 1999; Sane & Dickinson 2002, eqs 5–6), rotational circulation C_rot 1.55, air density 1.2 kg/m³.
- Lift: **0.92 body weights** (inside 0.9–1.3, near the bottom); 0.06 BW forward; no side force. Angle-of-attack sensitivity: 35° 0.87, 40° 0.91, 45° 0.92, 50° 0.90. With Fry's measured wing (R 2.39 mm, 2.16 mm², r̂₂² 0.35) the same kinematics give about 1.26 BW, and with Lehmann & Dickinson 1997 kinematics (162°, 209 Hz) about 1.13 BW, so the margin depends on the NeuroMechFly wing being small.
- Steering, right side at full activation (change from hover; model N m, and relative to weight × wing length): b2 roll −4.9e-6 (−0.053), pitch −3.7e-6, yaw +3.8e-6 (+0.041), lift +0.12 BW. A larger right stroke banks and yaws the fly to the left, as in flies. The yaw torque is 9.3e-10 N m in real-fly units (÷ S⁴), the order of saccade torques (Fry et al. 2003). Lift change of the other classes: hg3 +0.09, b1 +0.035, iii3 +0.03, i1 −0.06, hg1 −0.06, b3 −0.03, hg4 −0.02, i2 −0.01, ps1 0 (frequency rises as amplitude falls at constant power).
- Scaling: with real air density on the scaled geometry, aerodynamic force scales as S³, like weight, so force/weight is preserved. The Reynolds number scales as S^1.5 (23× at S = 8) and is not preserved; the coefficients are the real-fly (Re about 100–200) set.

**Step cost** (ms of wall time per 32 ms agent step, median / p95 over simulated 5–35 s, one fly on the floor):

| body | controller | median / p95 | stability |
|---|---|---|---|
| M1 PROTO (Hinge2 joints, spring rest at the rig zero) | silent, torque mode | 14.43 / 18.11 | falls at 3.0 s |
| M2 PROTO (hinge pairs, joint zero at neutral) | silent, torque mode | 23.37 / 29.83 | stays up 45 s, sags to 26° tilt |
| M2 PROTO | all 21 MNs cycling (`mode=cost`), aero on | 23.33 / 28.53 | falls at 1.2 s (no posture control) |
| M2 PROTO | M1 hold test, position hold | 45.07 / 52.11 | stable 120 s, 6 contacts, tilt 0.003°, joint drift 0.0008 rad (M1: 24.97 / 28.42) |
| M2 PROTO | M1 PD test, torque mode | 22.23 / 25.90 | stable 120 s, 6 contacts, tilt 1.5° (M1: 10.7–12.5) |

The muscle layer itself costs nothing measurable; the hinge pairs (78 more ODE rows) cost about 1.6×. The standing results of M1 hold on the revised PROTO.

**Hinge2 with the axis-2 stop fix** (13:30–13:50Z, same harness and image, `--physical-hinge2` PROTO, the patched `libode.so` mounted over the image's; hinge pairs re-run in the same session with the image's own library; load average about 8, with three runaway background virus scans holding about 3 cores, so compare within this table only):

| body | controller | median / p95 | stability |
|---|---|---|---|
| Hinge2, fixed ODE | silent, torque mode | 16.53 / 26.55 | stays up 45 s, sags to 26.2° tilt |
| hinge pairs | silent, torque mode | 26.94 / 39.73 | stays up 45 s, sags to 26.0° tilt |
| Hinge2, fixed ODE | M1 PD test, torque mode | 15.60 / 19.39 | stable 120 s, 6 contacts, tilt 1.458°, joint drift max 0.062 rad (abdomen pitch) |
| hinge pairs | M1 PD test, torque mode | 26.52 / 35.28 | stable 120 s, 6 contacts, tilt 1.462°, the same drift |
| Hinge2, fixed ODE | M1 hold test, position hold | 30.71 / 42.27 | stable 120 s, 6 contacts, tilt 0.003°, joint drift 0.0008 rad |
| Hinge2, fixed ODE | all 21 MNs cycling (`mode=cost`) | 12.79 / 19.48 | falls at 1.15 s (hinge pairs: 1.2 s; no posture control) |
| Hinge2, unfixed ODE (control) | silent, torque mode | 13.62 / 19.20 | falls at 34.4 s, 30° tilt: the sagging joints reach an axis-2 stop and run away |

With the fix, Hinge2 joints cost 0.59–0.61× the hinge pairs and behave the same. The tethered single-MN probe on the Hinge2 body matches the hinge-pair probe: every MN moves the same main joint in the same direction, and the largest difference in peak angle is 0.2 % (lm CTr pitch, 1.1433 vs 1.1453 rad).

**Unit tests.** `make test` in `nm_api_robot_controller`: 847 fly checks in six groups, all passing, beside the unchanged legacy FlyEffectors checks:
- the compiled tables match `mn_joint_map.csv` and `body_spec.json`;
- the label contract: every CSV MN resolves by root id (renamed labels too), DNs and unknown ids drive nothing, flight and proboscis types resolve by token, effector counts, the io_alignment parser, the spike trace;
- body selection (legacy PROTOs and `NM_FLY_BODY=legacy` keep FlyEffectors) and the aero switch;
- activation step response at the stretched constants, and the Hill curves;
- leg muscles: no torque without excitation, the FETi direction and its single joint, decay after excitation, agonist/antagonist sum (037 + 042 on the right ThC), left/right mirror (040 vs 030) and the mirrored axes of all 21 right-leg DOFs;
- wings: the 18 flight classes, no force with power off, hover lift 0.9–1.3 BW, pitch trim, no side force, b2 steering signs and their left/right mirror, and a silent network never starting the flight motor.

### M1c results (2026-12-14, laptop)

Setup as for M2: Webots R2027a in the soak image (2 CPUs, 3 GB, no network), `basicTimeStep` 8. Laptop load average 2.3–9 (a virus scan and a browser were running), so compare costs only within one table. Generator: `tools/drosophila-body` (a full run now writes both sexes; `--sex female|male|both`). Controllers: `simulation_environment` branch `feat/fly-m1c`.

**Proboscis chain** (D26–D28). Angles are anatomical (`body_spec.json` `joint_zero` gives the Webots zero); + is protraction, leftward yaw, extension and opening.

| motor | joint | neutral (rad) | range from neutral (rad) | collider | source |
|---|---|---|---|---|---|
| `rostrum_pitch` | head → rostrum, Hinge | −0.15 | −0.15 … +1.39 | capsule | flybody `rostrum` (sign flipped), widened to hold the neutral; retraction stop 0.10 rad lower (D33) |
| `haustellum_yaw`, `haustellum_pitch` | rostrum → haustellum, hinge pair (D18) | 0, −0.55 | ±0.087; −0.25 … +2.14 | capsule (shaft and bulb) | flybody `haustellum_abduct`, `haustellum` (sign flipped; retraction stop 0.10 rad lower, D33) |
| `labellum_pitch` | haustellum → labellar base, Hinge | 0 | −0.35 … +0.70 | none | estimate (D27) |
| `labellum_l_open`, `labellum_r_open` | base → each lobe, Hinge on the lobe's dorsal line, mirrored | 0 | −0.05 … +1.05 | capsule; bumper TouchSensor (D32) | flybody `labrum_left`/`labrum_right` |

Passive stiffness and damping are flybody's, Froude-scaled; the motors are rated 1e-8 N m (real). The proboscis mass, merged into the head until M1b, now sits on its own solids; total mass, COM and the stance are unchanged. Six motors more: 58 DOFs; ODE rows 366 in torque mode (M2: 330, +36) and 418 in position hold (M2: 376, +42).

Muscle drive per DOF (one side's full drive, real N m, D27): rostrum 2.29e-9, haustellum yaw 1.44e-10, haustellum pitch 3.53e-9, labellum 1.16e-9, each lobe 1.73e-9. A class's MNs share it (1/n per MN, n = MNs per side in BANC v888).

**Reach.** Lowest labellum point above the floor with the fly standing at the neutral pose (thorax origin 1.18 mm, male 1.04 mm):

| pose | female (mm) | male (mm) |
|---|---|---|
| rest (neutral) | 0.993 | 0.873 |
| feeding (McKellar et al. 2020: rostrum +78°, haustellum +96° from rest) | 0.512 | 0.450 |
| every proboscis joint at its range limit | 0.398 | 0.350 |

The proboscis cannot touch the floor while the fly stands in the NeuroMechFly neutral pose (decided: no anatomy change; Outcomes).

**Tethered proboscis single-MN probe.** The tethered variant (D23), `NM_FLY_AERO=0`, labels `MN:<class>:<L|R>` (one MN per slot), each MN alone at excitation 1 for 3 s, then 6 s of recovery, after a 6 s warm-up and a silent slot. The proboscis joints do not move in the silent slot (< 1e-12 rad; leg noise ≤ 0.009 rad). Deflection: change at the end of the window against the 0.5 s before it (peak in brackets); expected: the static balance of the class's drive against the joint spring.

| class (MNs/side) | documented action | moved (rad) | expected (rad) | off-target, proboscis / rest of body | result |
|---|---|---|---|---|---|
| MN9 (1) | rostrum protraction (PER), haustellum extension | rostrum +0.763, haustellum +0.353 | +0.765, +0.353 | ≤ 0.0004 / 0.0018 (neck pitch) | pass |
| MN4 (3) | haustellum extension, yaw to its own side | haustellum +0.391, yaw +0.016 (L) / −0.016 (R) | +0.392, ±0.016 | ≤ 0.001 / 0.0009 | pass |
| MN6 (1) | labellar extension | labellum +0.384 | +0.385 | ≤ 0.0008 / 0.0008 | pass |
| MN7 (2) | labellar abduction (own lobe opens) | own lobe +0.289, other lobe < 0.0001 | +0.289 | ≤ 0.0001 / 0.0002 | pass |
| MN1 (2) | rostrum retraction, haustellum flexion | rostrum −0.165 (−0.165), haustellum −0.177 (−0.177) | rostrum onto its stop (−0.15); haustellum −0.177 | ≤ 0.0001 / 0.0012 | pass; the rostrum at its stop |
| MN2D (2), MN2V (1) | rostrum retraction | rostrum −0.165 (−0.165) | onto the stop (−0.15; −0.191 and −0.382 without it) | ≤ 0.0003 / 0.0008 | pass, at the stop |
| MN3 (2) | haustellum flexion | haustellum −0.257 (−0.281) | onto the stop (−0.25; −0.589 without it) | ≤ 0.0003 / 0.0002 | pass, at the stop |
| MN8 (1), MN5 (1), MN12D (1) | no positioning action (MN8: conflict flagged; MN5, MN12D: pump) | nothing | nothing | 0 / 0 | pass |

Every class moves its own joints in the documented direction, left and right alike; the other proboscis joints stay below 0.001 rad and the body below 0.002 rad (the head's reaction to a full rostrum swing). Every joint returns within 1e-4 rad after 6 s. No step hit the torque clamp. The retractor rows are the rerun after D33. With flybody's stops (0.05 rad below rest for the rostrum, 0.15 rad for the haustellum) every retractor drove its joints onto them: MN1 rostrum −0.065 and haustellum −0.155, MN2D and MN2V rostrum −0.065, MN3 haustellum −0.158 (the other classes gave the same values as now). With the stops 0.10 rad lower (D33), MN1's haustellum flexion settles at its spring balance; the rostrum retractors and MN3 still reach the new stops (a soft stop, 0.015 rad past), because one side's drive is sized by the much larger extension excursion of each joint (D27).

**Labellum contact.** Tethered at the standing height, a 0.6 mm-high block under the head (x 0.25–0.65 mm, ±0.08 mm), and the same world without the block. Phases: rest 3 s (silent), extend 4 s (every MN9, MN4 and MN6 of both sides at 1), open 1.5 s (+ MN7), release 6 s (silent). Steps with contact (left / right lobe; 8 ms steps):

| phase | with block | last 0.5 s | without block |
|---|---|---|---|
| rest (375 steps) | 0 / 0 | 0 / 0 | 0 / 0 |
| extend (500) | 468 / 467, first at 0.096 s | 63 / 63 (all) | 0 / 0 |
| open (188) | 162 / 163 | 58 / 59 | 0 / 0 |
| release (750) | 7 / 16, all in the first 0.13 s | 0 / 0 | 0 / 0 |

On the block the extension stops at rostrum +1.18 rad from neutral instead of its stop (+1.39): the lobes and the haustellum rest on the block. Without it the lobes stay at least 0.63 mm (lobe origin) above the floor.

**Gustatory sites** (D29). Named `Pose` nodes `GUST_<NAME>` on their solids; `body_spec.json` lists each with its solid, position (both ends for a segment), organ, sensillum count, GRNs per sensillum, GRN classes, confidence and source.

| organ | sites | sensilla, female | sensilla, male |
|---|---|---|---|
| labellum: L-type, I-type, S-type taste bristles and taste pegs (per lobe) | 8 | 9 + 11 + 11 + 30 per side | same |
| pharynx: LSO (haustellum), VCSO and DCSO (rostrum), per side | 6 | 9 + 3 + 2 per side | same |
| legs: tibia (presumptive), tarsomere 1, tarsomeres 2–5, per leg | 36 | 66 + 38 + 104 | 66 + 46 + 116 |
| wings: anterior margin (a segment, 0.15–0.95 of the span) | 2 | 40 per wing | same |
| ovipositor (female) | 1 | 10 | – |
| **total** | 53 female, 52 male | 448 | 458 |

**Male body** (D30). `DrosophilaMelanogasterMale.proto` and `body_spec_male.json`: 0.689 mg (female 1.004), stand height 1.039 mm (1.180), the same 58 motors and row count. Visual differences: tergites A5 and A6 solid dark, a shorter rounded terminal segment, procedural terminalia, an 11-tooth sex comb on each foreleg basitarsus, the male venation, and the male tarsal sensillum counts.

**Standing PD test** (M1 PD test, torque mode, 65 s, same session as the cost runs):

| body | median / p95 (ms) | contacts | tilt | joint drift max |
|---|---|---|---|---|
| female | 19.54 / 26.50 | 6 throughout | 1.459° | 0.062 rad (abdomen pitch) |
| male | 23.30 / 28.74 | 6 throughout | 1.390° | 0.062 rad (abdomen pitch) |

Both sexes stand level on six tarsi, as the M2 body did (tilt 1.46°, the same drift). Rerun after D33 (15:39–15:42Z): female 20.24 / 24.59 ms, male 21.97 / 25.08 ms, with the same contacts, tilt and drift.

**Step cost** (silent body, torque mode, `mode=cost level=0 ramp=0`, ms of wall time per 32 ms agent step over simulated 5–35 s; M2 = `origin/main` PROTO and probe, M1c = this branch; runs alternated in one session):

| round | M2 body | M1c body | M1c / M2 |
|---|---|---|---|
| 1 | 16.26 / 22.59 | 20.19 / 26.20 | 1.24 |
| 2 | 14.79 / 20.40 | 17.86 / 24.77 | 1.21 |

The proboscis adds 36 ODE rows in torque mode (+11 %) and costs about 1.2×. Part of the difference is contact: the silent M1c body sags onto its rostrum, then its head, rolls 16° and passes the 30° tilt mark at 34.3 s, while the M2 body (proboscis visual only) sags to 26° and stays there (Surprises).

**Visual gaps of M1b.**

| gap | M1c |
|---|---|
| traced venation | closed: Houle et al. 2017 landmark means (12 landmarks, female and male) fitted onto the NeuroMechFly outline, vein tips on the margin within 0.016 mm (male 0.021 mm); costa, L1–L5 and both crossveins drawn through them; L6 and the fringe stay procedural (D31) |
| ocellar triangle | closed: a dark triangle on the vertex around three 0.02 mm lenses (D31) |
| scanned antennae | closed for the funiculus (the NeuroMechFly scan, remeshed); the arista stays procedural; the scanned surface is lumpier than the fitted ellipsoid (owner's view) |
| wing base | open: the basal wing still passes into the thorax side because the hinge sits low; moving the hinge or adding a base mesh changes the wing geometry that the M2 aerodynamics uses, so it waits for the owner's review |
| male variant | closed (D30) |
| proboscis | now jointed; the renders show it retracted and in the feeding pose |

Renders (1280 × 960) in `docs/research/drosophila-body-renders/`: `m1c_female_{side,top,front,threequarter,head}.jpg`, `m1c_male_{side,top,front,threequarter,head}.jpg`, `m1c_female_feeding_{side,front,head}.jpg` (proboscis held in McKellar's feeding pose and the lobes opened, render only) and `m1c_male_comb.jpg` (left foreleg basitarsus). Checklist rows that change from M1b: the proboscis (jointed, retracts under the head, extends with open lobes), the ocelli (lenses on a dark triangle), the abdomen (a male with dark A5–A6 and a rounded tip), the wings (traced venation), the legs (male sex combs). The other rows stand as in M1b.

**Unit tests.** `make test`: 1039 fly checks (M2: 847). New: the proboscis tables against `body_spec.json`, every unit within its maxTorque, the sign of each class's action, MN7's sidedness, the classes that move no joint, and the all-on clamp. Generator: `cargo test` (7 tests: the clipped remesh, Froude similarity of the male, the proboscis chain's motors, ranges and touch sensors, the gustatory sites against the taste record, the male variant's meshes, the landmark fit, and the PROTO's touch, site and motor nodes).

### M3 results (2026-12-15, laptop)

All runs: the acoustics-2 Webots runtime image (`ghcr.io/neuralmimicry/webots-nm-runtime@sha256:2a692a84…`), headless, `--network=none --cpus=2 --memory=3g`, `basicTimeStep` 8, `NM_FLY_AERO=0`.

**Channels** (`drosophila_senses_v1`, D44): 322 groups, 4824 channels in the female and 4828 in the male. Every label follows `dros_s_<organ>_<site>_<class>[_<tuning>][_<k>]` and its row names the BANC v888 class and the male CNS v1.0 types (`sensory_channels.csv`).

| organ | groups | channels (female / male) | driven by |
|---|---|---|---|
| femoral chordotonal organ (`feco`: claw, hook, club) | 30 | 90 | FTi angle and velocity (claw tonic, hook phasic, club vibration and bidirectional movement) |
| other chordotonal organs (`co`: TiTa, neck) | 14 | 16 | TaTa and neck angles |
| hair plates (`hp`: coxa, trochanter, prosternum) | 24 | 42 | ThC, CTr and neck angles near the range limits |
| campaniform sensilla (`cs`: trochanter, femur, tibia, tarsus, thorax) | 32 | 62 | joint moment left after the passive elements (D49) |
| mechanosensory bristles (`brs`; male sex comb) | 38 | 42 / 44 | contact on the part |
| taste-bristle and taste-peg tactile, pharyngeal mechanosensory (`tbt`, `tpt`, `phm`) | 10 | 10 | tarsal and labellar contact, ingested flow |
| gustatory receptor neurons (`grn`) | 114 | 148 / 150 | contact × the touched surface's substances through each class's dose–response (D48) |
| halteres, wing base, tegula (`hal`, `wingb`, `teg`) | 26 | 40 | body rotation while the wings beat, wing stroke |
| Johnston's organ (`jo`) | 12 | 20 | antennal deflection (C/E), own wingbeat vibration and airflow (A, B, D; no sound field, D47) |
| abdominal proprioceptors (`abdpp`) | 2 | 2 | abdomen pitch |
| olfactory and hygrosensory receptor neurons (`orn`, `hrn`) | 14 | 26 | odour sources (Q / r) and wet surfaces |
| photoreceptors (`eye`: R1–6, R7, R8 per ommatidium) | 6 | 4326 | two cameras, 721 ommatidia per eye (D46) |

**Senses probe** (`drosophila_muscle_probe mode=senses`, tethered variants of both sexes, a dark world without lights, eyes on). The probe reads all 4824 (female) and 4828 (male) channels every step and compares each channel's spike count in a window with the stimulus against the window before it (changed: |Δ| > max(3, 25 %)). Logs `senses_f11.log`, `senses_m8.log` in the scratchpad (not kept). The reruns with the pose-tracking build (`senses_f12.log`, `senses_m9.log`) are byte-identical. (The probe takes its frames on simulated time, so its runs repeat exactly; fleet frames do not, D56.) After the review fixes (D56; `senses_f13.log`, `senses_m10.log`) the female's changed channels are the same in every trial, and the male's dry-foot trial loses `cs_lh_fe_1`, because his campaniform fields now read his own (softer) joints.

| stimulus | changed (female / male) | outside the expected organs | changed groups |
|---|---|---|---|
| null (nothing changes) | 0 / 0 | 0 / 0 | – |
| lf FTi flexed 1.13 rad (other joints ≤ 0.009 rad) | 13 / 13 | 0 / 0 | lf FeCO 11 / 10, lf campaniform 2 / 3 |
| rm CTr pitch −0.76 rad (others ≤ 0.012 rad) | 4 / 4 | 0 / 0 | rm hair plates 2, rm campaniform 2 |
| lh ThC pitch 0.87 rad (others ≤ 0.016 rad) | 3 / 3 | 0 / 0 | lh hair plates 2, lh campaniform 1 |
| neck yaw 0.20 rad | 3 / 3 | 0 / 0 | neck chordotonal organs 2, left prosternal hair plate 1 |
| abdomen pitch +1.75 rad (lifted off its stop) | 2 / 2 | 0 / 0 | abdominal proprioceptors flex and ext |
| dry block under the lh foot | 4 / 5 | 0 / 0 | lh campaniform (2 / 4 channels), lh tarsal bristle (female), lh taste-bristle tactile |
| water block against dry | 4 / 4 | 0 / 0 | the four hygroreceptor channels (Ir68a, Ir40a; the leg has no water GRN) |
| sucrose 0.1 M against water, lh foot | 4 / 4 | 0 / 0 | lh ta2–5 sugar Gr5a and Gr64f, two members each |
| caffeine against water, lh foot | 2 / 2 | 0 / 0 | lh ta2–5 bitter Gr33a |
| 7,11-heptacosadiene against dry, lf foot | 4 / 4 | 0 / 0 | lf ta2–5 ppk23⁺ ppk25⁺ (F cells) and Ir52 |
| light 60 mm model to the left | 138 / 138 | 0 / 0 | left-eye photoreceptors only |

Loading a foot or deflecting a joint changes only that leg's or joint's own channels, and a substance changes only the GRN classes that respond to it at the touched site. The labellar trials (proboscis extended by probe torques and clamped, a block raised under the lobes, the substance swapped while the block stays in contact):

| trial | female: changed GRN and HRN channels | male | mechanical strays (also in the null trial) |
|---|---|---|---|
| null (water against water) | none | right-lobe water cells (the right lobe touched on 19 % of the base window's steps and 0 % of the test window's) | neck chordotonal `_0` members, labellar bristles |
| water against dry | left `l_water`, `s_water`; the four HRN channels | both lobes' `l_water`, `s_water`; the four HRN channels | the same |
| sucrose 0.1 M against water | left `l_sugar`, `i_sugar`, `s_sugar`; `l_water` and `s_water` (osmotic inhibition) | the same on both lobes (right `i_sugar` excepted) | the same |

The left lobe touched the block on 96–100 % of the test steps, the right on 0–12 % (the block sits under both lobes, but the lobes rock on it). The strays come from contact chatter: the lobes rock on the block, the labellar bristles report each new touch, and the head's small motion crosses the lowest neck chordotonal threshold. The null trial, with the same contact and no substance change, shows them too.

**Import check.** The M4 importer (aarnn_rust #146 at a2c52671) run with this table, outputs in the scratchpad only: BANC 496 of 498 channels with afferents (9300 of 9757 afferents with a kept synapse), male CNS 493 of 502 (6394 of 6528). The groups without afferents are the documented absences (D50).

**Step cost** (ms per 32 ms agent step, median / p95). The M1c cost harness with the `--physical-hinge2` M3 PROTO on the acoustics-2 image, `NM_FLY_AERO=0`. Each figure is the mean of two alternating rounds (5–6, 01:46–02:01Z) on a quiet laptop (load 3.7 mean, 4.8 max); a load monitor confirmed that no other heavy job ran. Rounds 1–4 are not used: another agent's benchmark (up to 9 cores) overlapped most of them, and rounds 1–2 ran before the load monitor.

| world | `mode=cost` (the harness of the 15.1 ms baseline: all MNs cycled, no posture control) | standing PD |
|---|---|---|
| M1c + hinge2, no senses (`h2_cost`; `h2_pd` = `drosophila_hold_neutral mode=pd`) | 10.8 / 13.3 | 12.8 / 16.0 |
| the probe's PD twin, no senses (`c_pd`) | – | 12.4 / 14.8 |
| senses, eyes off (`s_cost`, `s_pd`) | 12.0 / 14.8 | 12.6 / 15.4 |
| senses, eyes off, before pose tracking (`*_old`) | 13.2 / 16.2 | 13.9 / 18.1 |
| senses with eyes (`s_cost_e`, `s_pd_e`) | 17.7 / 25.3 | 22.3 / 29.9 |

Breakdown:
- Without the eyes the senses add 1.2 ms under `mode=cost` (+11 %) and 0.2 ms on the PD stand (within run-to-run spread). The Webots-free update alone is 0.8–0.9 ms per agent step (a bench of `fly_senses.hpp`).
- Pose tracking saved 1.2–1.4 ms per agent step: the untracked getters had cost more than the sense models.
- The eyes add 5.7 ms (`mode=cost`) and 9.7 ms (PD stand): two 225 × 256 renders every 32 ms with software GL in the container. Pooling them into ommatidia costs about 0.1 ms. Why the standing body costs more was not investigated.

The same harness gave 15.1 / 16.6 ms for M1c + hinge2 on 14 December at 21:40Z; today's laptop runs it at 10.8 / 12.8 ms. Scaled by the same-session ratios, the M3 fly would cost:
- eyes off: about 16.7 (`mode=cost`) and 16.3 ms (PD) against 15.1 / 16.6;
- eyes on: about 24.7 and 29.0 ms.

All are inside the 32 ms budget on the laptop. With the eyes on, a soak host at the 13 December ratio (2.1–2.6×) would not be (Risks).

**Owner calls** (each with the recommendation):
- Abdomen tone: the abdomen hangs on its ventral stop at rest (Surprises). Recommendation: tone from the abdominal MNs once M4/M5 give them muscles (D15); no controller tone.
- Vision in the network: M4 leaves the 4326 photoreceptor channels out of the dense runner (its D37). Recommendation: keep them in the contract and bind them when a sparse or column-reduced optic lobe can take them.
- R7 has no UV (the camera has none; R7 = blue). Recommendation: accept until a behaviour needs UV.
- D47's assumptions (JO zones C/E direction, hair-plate set points; the TiTa sign now follows the PROTO geometry, D56). Recommendation: accept, and test each against the M5 reflexes.
- The male's muscle layer (the leg muscles, proboscis and wing forces of `fly_body.hpp`) still uses the female's constants; his senses now use his own (D56), and his PROTO now selects the bio body. Recommendation: per-sex muscle tables with the M4 networks (the M1c open item), before a male flies in the fleet. Done in M7 (D58).
- Middle- and hind-leg campaniform fields rest on 2 typed neurons per leg (D50). Recommendation: keep the typed selectors (connectome data) rather than add untyped proprioceptors.
- Channels absent in a connectome (D50: middle-leg taste-bristle tactile; male front-leg TiTa CO, right JO-D, Ir52c/d). Recommendation: keep them as channels without afferents; growth can connect them, and a later male CNS release may type them.
- The "aversive" labellar class is bound to high salt. Recommendation: accept until BANC annotates acid or high-salt cells.
- Wing-margin taste has no channels (Risks). Recommendation: add a wing collider and the wing-margin rows together in M3b.
- Johnston's organ has no sound field (D47). Recommendation: drive it from the Webots fork's acoustics in M3b (courtship song).
- Eye cost: 5.7–9.7 ms per agent step on the laptop (step cost above), likely over budget on a soak host. Recommendation: keep the eyes on at the 32 ms period, and measure them on a soak host in M6. If a host misses the budget, take these steps in order:
  1. halve the camera resolution again (113 × 128: 1.37° per pixel, still about 3 pixels per 4.5° acceptance FWHM, so the 721 ommatidia keep their sampling);
  2. lengthen the eye period;
  3. `NM_FLY_EYES=0` only as the last resort, because it blinds the network.
- At most one spike per channel per frame (the API's input threshold): intensity travels as range-fractionated members. In the probe a frame is 32 ms of simulated time; in the fleet a frame follows the controller's wall-clock inference interval, so the simulated time it spans varies with the real-time factor and frame contents do not repeat from run to run (D56). Recommendation: accept for M4/M5; a multi-spike input path, or frames on simulated time in the fleet, is a runner or controller change.
- `auto` still resolves to `devices` for the bio fly, and under `devices` the new eye cameras become device channels (sampled at `NM_WEBOTS_CAMERA_PERIOD_MS`). Recommendation: switch `auto` to `drosophila_senses_v1` at M7. Done in M7 (D59).
- Humidity rises by the distance to a wet surface's centre, not its nearest point. Recommendation: accept until M3b's humidity field.
- Labellar contact chatter (bumper lobes) and, in the tethered probe body only, no thorax contacts (its thorax is a separate Solid). Recommendation: accept both.

**Unit tests.** `make test`: 22380 fly checks (M1c: 1039); 22890 after the review fixes (D56). New: the sense tables against the CSV and `body_spec.json` (labels unique and well formed, counts, pattern expansion); label resolution (every channel mapped to an organ, the male-only channels silent on a female, foreign labels reported, counts per modality, a right twin for every left channel); the substance-table parser; and selectivity on synthetic body states without Webots: a resting body, FTi flexion and its velocity, leg load, foot contact, sucrose and caffeine under a foot, the labellum with the lobes closed and open and with and without the pump, haltere rotation only while beating, Johnston's organ under a head roll, odour at one antenna, light in one eye, the frame latch, and the dose–responses (sugar cells rise with sucrose and are blocked by bitter, water cells fall with solutes, the pheromone cells split by sex). Added with D56: mirror-symmetric stimuli (still air, air from the front, a pitched head, the own wingbeat) drive the two Johnston's organs alike zone by zone, and a head roll drives them oppositely; TiTa flexion and extension drive only the matching chordotonal neuron (front and hind leg); the per-sex tables against both body specs, weight in proportion to mass, each sex's terminalia zone, and a male CTr angle held by his own spring loading no campaniform sensillum (held by the female's, it does); the pharynx tasting only a drinking lobe; the tolerant parser and its reports, unknown taste classes left unmapped, and `channel_index` gaps and duplicates rejected; no photoreceptor burst at an eye's first image; tarsal vibration driving only that leg's club neurons; and the tegula reading the wing pose. Generator: `cargo test` 8 tests, clippy clean, rustfmt clean; regenerated outputs byte-identical. Parity: the drosophila PROTOs, meshes and both CSVs match. The script still reports 15 files M3 does not touch: the legacy robots, configs, worlds and the NAO UDS controller, which diverged at simulation_environment's R2027a conversion. The legacy drosophila PROTOs and world are among them.

### M4 results (2026-12-14, laptop)

Importer: `aarnn-connectome-import bio` (new modules `dataset.rs`, `fly_motor.rs`, `channels.rs`, `bio.rs`; `inspect` and `malecns-r1r6` subcommands). Configs `configs/connectome/drosophila_banc_bio.toml` and `drosophila_malecns_bio.toml`. Reports, tables and the regeneration commands are in `docs/research/drosophila-network-m4-2026-12-14/`. The networks are not in git (`network_*.json` is ignored); they sit in `~/.cache/aarnn-assets/networks/` on the laptop, with their SHA-256 in the reports (D41).

**Layout (D34).** One hidden layer, so every connectome edge between two hidden cells has a slot (`w_hh_rec[0]`). Inputs are the sensory channels of the M3 contract (`w_in`), outputs are MNs (`w_out`), there is no direct sensory → MN slot, MNs have no outgoing slot and inputs take no synapses. Those edges are counted, not silently lost. Weight = synapse count × 0.05 × the sign of the presynaptic transmitter (D38); edges below 3 synapses are left out (D40).

**The two networks.**

| | BANC v888 (female, slot 06) | male CNS v1.0 (male, slot 09) |
|---|---|---|
| Sensory channels | 498 (all 502 non-eye channels minus the 4 male-only) | 502 |
| Afferents dealt to them | 9,757 (9,301 with a kept synapse) | 6,528 (6,394) |
| Channels with an afferent / driving the network | 496 / 496 | 493 / 490 |
| Hidden cells | 12,006: 1,312 DN, 918 AN, 6,809 VNC, 2,965 central brain, 2 PSI (D53) | 12,007: 1,316 DN, 1,016 AN, 6,667 VNC, 3,008 central brain |
| Output MNs | 727: 391 leg, 62 wing, 49 neck, 57 proboscis/pharynx, 168 abdomen | 764: 387 leg, 61 wing, 43 neck, 59 proboscis/pharynx, 214 abdomen |
| MN muscle side (D52) | exit nerve 616; unresolved 111 (abdominal nerve trunk) | BANC type laterality 582 (22 opposite the soma); unresolved 182 |
| Kept synapses (H→H, S→H, H→MN) | 7.46 M, 0.91 M, 1.40 M | 19.2 M, 1.83 M, 2.55 M |
| Weight entries (H→H, S→H, H→MN) | 603,717; 37,202; 77,215 | 1,081,920; 43,939; 102,487 |
| Largest \|w\| (H→H, S→H, H→MN); entries above 1.0 | 41.9, 79.5, 35.7; 111,846 | 93.9, 160.0, 50.5; 277,206 |
| Network file | 327 MB (sha256 97900937…) | 333 MB (sha256 3e2fb6f7…) |

Hidden cells: every DN, the named PER cells, then a premotor-first fill to 12,000 (D35). Excluded MNs (no joint in the body, D36): BANC haltere 27, antenna 10, thoracic-abdominal 18, crop 7, uterus 6, eye 4, salivary 2, unknown 2; male CNS haltere 16, antenna 8, crop 6, multiple segments 6, eye 4, salivary 2, and 9 brain MNs with no BANC match and no class name.

**Checks.**

| Check | BANC | male CNS |
|---|---|---|
| Devices with a label-matched, driving neuron | 122 of 124 (fail: the mid-leg tarsal taste-bristle tactile channels; BANC v888 annotates none) | 122 of 128 (fails listed below; 114 with the table of 31144050) |
| MN premotor input kept, median (p10–p90) | 0.85 (0.62–0.93) | 0.89 (0.57–0.96) |
| — legs / wing / neck / proboscis / abdomen | 0.88 / 0.85 / 0.88 / 0.82 / 0.75 | 0.80 / 0.92 / 0.91 / 0.85 / 0.94 |
| Direct sensory → MN input dropped (no slot), median (max) | 1.1 % (17.8 %) | 0.4 % (15.7 %) |
| DNs with a path to an MN | 1,310 of 1,312 (DNg08_b R, DNp59 L have none) | 1,314 of 1,316 (two untyped DNs) |
| Hidden cells with a path to an MN | 12,000 of 12,006 | 12,004 of 12,007 |
| Runner load, growth on | yes (21 s load, 5.57 GB peak, 2 newborns in 900 steps) | yes (33 s load, 5.91 GB peak, 3 newborns in 900 steps) |
| Imported synapses after 900 steps (D51) | none changed sign, value or presence; largest \|w\| and entries above 1.0 unchanged | the same |

Male CNS device failures with M3's corrected table (726ba7d1, D50): the front-leg TiTa chordotonal organs (no male chordotonal type enters ProLN), the front-leg tarsomere-1 Ir52c/d GRNs (not identified) and the middle-leg taste-bristle tactile channels (neither connectome has a middle-leg SNch10); the right JO-D group is documented absent (the male CNS types JO-D on the left only) but its device is driven by the other JO zones. With the table of 31144050 there were 14 failures; D50's typed selectors fixed the front-leg hair plates, the front and hind taste-bristle tactile channels, the terminalia bristles and the palp ORNs. Channel coverage, 31144050 → 726ba7d1: BANC 496 → 496 of 498 channels with afferents (9,878 → 9,757 afferents), male CNS 478 → 493 of 502 (6,810 → 6,528). The afferent totals fall because the leg campaniform channels now take only typed campaniform neurons (2 per middle or hind leg instead of 2–10 leg orphans) and the male abdominal bristles only the MANC types of BANC's abdomen bristles on AbN2–4 (451 → 235 left, 438 → 241 right); the BANC front-leg TiTa channels gain type-matched orphans (left 2 → 3 and 1 → 2, right 6 → 10 each). Pools shared by channels: BANC 40 channels share an afferent (the bilateral campaniform pools; 0 before), male CNS 68 (34).

**Pathways.**
- PER (BANC): 75 of 78 labellar sugar GRNs, all 16 second-order cells, the 3 Fdg, the 6 premotor cells and both MN9 are in the network. Synapses kept from each stage to the later stages: GRN 89 %, second order 90 %, premotor 100 %. Fdg makes only 3 synapses onto the later stages in BANC v888, all below the threshold (Surprises). Shortest kept path GRN → MN9: 2 hops. Male CNS: 43 of 44, 16, 2, 6, 2; links 97 %, 95 %, —, 99.8 %.
- Leg sugar (BANC): 291 of 293 tarsal sugar GRNs; 79 % of their output synapses go onto VNC cells (the 94 % of the evidence counts VNC partners among all partners in the VNC); 98 % of their synapses onto AN13B002 and the PER second-order cells are kept, and 60 % of AN13B002's onto the second-order cells (25 synapses). Male CNS: 205 of 205, 99.9 %, 86 %.
- Food odour (BANC): 381 of 415 ORN/HRN afferents of the seven odour classes, 287 of 699 antennal-lobe PNs; 85 % of the ORN → PN synapses are kept. Male CNS: 309 of 320, 183 of 686 PNs, 78 % (the palp ORNs now enter through MxLbN, D50; 273, 179, 63 % before).

**Size and the runner (D35).** Measured with `runner_step_bench` (features growth3d, morpho; 16 Rayon threads; laptop; scope MemoryMax 8 G):

| Hidden cells | Peak RSS | Steady RSS | ms per step (mean) | Result |
|---|---|---|---|---|
| 8,175 (S 1,815) | 2.65 GB | — | 112 | ok |
| 12,175 (S 1,815) | 5.36 GB | 5.0 GB | 234 | ok |
| 15,996 (DN + AN + whole VNC; S 1,815 or 8,033) | > 8 GB | — | — | killed at load |
| 12,006 BANC bio (S 498), final (D51) | 5.57 GB | — | 135 (p50 112) | ok, 2 newborns in 900 steps; hidden 153 Hz, MN 1.9 Hz |
| 12,007 male CNS bio (S 502), final (D51) | 5.91 GB | — | 148 (p50 117) | ok, 3 newborns in 900 steps; hidden 147 Hz, MN 9.8 Hz |
| 12,004 BANC bio (S 498), before D51 | 5.44 GB | 4.4 GB | 262 (p50 210) | ok, growth committed 2 newborns (4 spawns) in 900 steps; hidden 152 Hz, MN 0.29 Hz |
| 12,007 male CNS bio (S 502), before D51 | 5.48 GB | 4.6 GB | 256 (p50 201) | ok, growth committed 3 newborns (6 spawns) in 900 steps; hidden 139 Hz, MN 0.39 Hz |
| PR #124 build (sparse presence counters, not merged; before D51): | | | | |
| 12,004 BANC bio (S 498) | 2.50 GB | 1.6 GB | 225 (p50 185) | ok; same digest and end state as main (bit-identical run), 2 newborns |
| 15,996 BANC, DN + AN + whole VNC (S 498) | 4.55 GB | 2.6 GB | 379 (p50 308) | ok, 2 newborns in 900 steps; hidden 140 Hz |
| 18,665 BANC, DN + AN + whole VNC + 2,669 brain (S 498) | 6.10 GB | 3.4 GB | 550 (p50 455) | ok, 3 newborns in 900 steps; hidden 147 Hz, MN 0.34 Hz |

The dense runner holds about 34 bytes per hidden² entry (weights, presence counters and more), and a newborn copies the whole recurrent matrix and its counters, so a 16,000-cell VNC does not fit 8 GB and the whole CNS (about 145,000 proofread neurons) would need about 700 GB. The step costs about 1.3–1.6 ns per hidden² entry. PR #124 (sparse presence counters, open) runs the same network bit for bit in 46 % of the peak memory, so DN + AN + the whole VNC fits 8 GB, and with 2,669 brain cells (18,665) peaks at 6.1 GB; the step time still grows with hidden² (550 ms at 18,665). At that size a premotor-first brain fill (709 SEZ premotor cells, then 1,669 coupled brain cells; 18,374 hidden) keeps the MN premotor input at median 0.87 (p10 0.67): legs 0.90, wing 0.92, neck 0.93, proboscis 0.85, abdomen 0.79, against 0.88 / 0.85 / 0.88 / 0.82 / 0.74 at 12,004, with 228 antennal-lobe PNs and 82 % of the ORN → PN synapses (12,004: 287, 85 %). Without brain cells (15,996) the proboscis keeps only 0.12 and no PN. Under the 20 Hz Bernoulli drive of the bench the hidden layer fires at about 140 Hz on average: the 0.05 scale was calibrated on the T1 leg extract and is not yet right for a 12,000-cell recurrent network (M5).

**Runner maintenance and the imported synapses (D51, D54, D55).** `runner_step_bench --sign-check` keeps the sign and value of every synapse at load and compares them after the run, with `NM_REALTIME_DISABLE_WEIGHT_MAINTENANCE` and `NM_REALTIME_IPC` removed from the environment (`env -u`), so the slow maintenance pass runs every 5 ms (178 passes in 900 steps). BANC, 900 steps of 1 ms, 20 Hz Bernoulli drive:

| Run | w | positive / negative, load → end | flipped + → − / − → + | vanished | value changed | largest \|w\| | entries above 1.0 |
|---|---|---|---|---|---|---|---|
| Profile maintenance (Dale 0.82, scaling 0.025), 300 steps | w_hh_rec[0] | 338,290 / 265,177 → 180,302 / 423,165 | 208,539 / 50,551 | 0 | — | 41.85 → 1.00 | 84,767 → 0 |
| Profile maintenance (Dale 0.82, scaling 0.025), 300 steps | w_in | 38,529 / 1,110 → 39,639 / 0 | 0 / 1,110 | 0 | — | 79.45 → 1.00 | 9,395 → 0 |
| Profile maintenance (Dale 0.82, scaling 0.025), 300 steps | w_out | 44,396 / 32,804 → 13,961 / 63,239 | 34,492 / 4,057 | 0 | — | 35.70 → 1.00 | 18,042 → 0 |
| Dale and scaling off, plasticity on (900 steps) | w_hh_rec[0] | 338,290 / 265,177 → 338,293 / 265,183 | 0 / 0 | 0 | — | 41.85 → 38.54 | 84,767 → 6,569 |
| Dale and scaling off, plasticity on (900 steps) | w_in | 38,529 / 1,110 → 38,530 / 1,113 | 0 / 0 | 0 | — | 79.45 → 78.96 | 9,395 → 6,833 |
| Dale and scaling off, plasticity on (900 steps) | w_out | 44,396 / 32,804 → 44,746 / 32,804 | 0 / 0 | 0 | — | 35.70 → 35.64 | 18,042 → 16,792 |
| Final (D51, D54, D55) | w_hh_rec[0] | 338,565 / 265,152 → 338,570 / 265,198 | 0 / 0 | 0 | 0 | 41.85 → 41.85 | 84,756 → 84,756 |
| Final (D51, D54, D55) | w_in | 36,096 / 1,106 → 36,096 / 1,106 | 0 / 0 | 0 | 0 | 79.45 → 79.45 | 9,048 → 9,048 |
| Final (D51, D54, D55) | w_out | 44,406 / 32,809 → 44,753 / 32,809 | 0 / 0 | 0 | 0 | 35.70 → 35.70 | 18,042 → 18,042 |
| Final, compressed schedule | w_hh_rec[0] | 338,565 / 265,152 → 338,574 / 265,157 | 0 / 0 | 0 | 0 | 41.85 → 41.85 | 84,756 → 84,756 |
| Final, compressed schedule | w_in | 36,096 / 1,106 → 36,096 / 1,106 | 0 / 0 | 0 | 0 | 79.45 → 79.45 | 9,048 → 9,048 |
| Final, compressed schedule | w_out | 44,406 / 32,809 → 44,595 / 32,809 | 0 / 0 | 0 | 0 | 35.70 → 35.70 | 18,042 → 18,042 |

The first two runs used earlier builds of the networks, from the sensory table of 31144050 (their w_in differs from the final one, and 3 of their 12,006 hidden cells, because D50's afferent changes move the coupling fill): the control with plasticity off, both before D55 and before the cancelled channel entries were dropped, which the plasticity run grew back from rounding noise (w_in 1,110 → 1,113 negative). The final rows are the networks from M3's corrected table (726ba7d1). The control shows the corruption the review found: within 300 steps the Dale pass and row scaling turned 208,539 excitatory recurrent synapses inhibitory and 50,551 the other way, and clamped every weight to 1.0 (84,767 recurrent entries were above it). With both off but plasticity on nothing flips, but plasticity can depress a synapse above the runtime bound of 1.0 and never potentiate it back, so the strong synapses ratchet down towards the bound (84,767 → 6,569 recurrent entries above 1.0 in 900 steps): D54. In the final networks the imported synapses are untouched: no sign, value or presence changed and the largest \|w\| and the entries above 1.0 are those of the file; the end counts grow only by the newborns' synapses (new rows and columns; none appeared between existing cells). The compressed run moves the developmental schedule into the 900 steps (dendrite stage at 10 ms, synaptogenesis 20 ms, refinement (the stage that enables pruning) 30 ms, myelination stage 500 ms; neuron removal after 20 ms without a bouton; sleep 100 ms in every 300 ms), so it runs through the stage policies and sleep that a fleet run reaches only after 5–160 s and checks that the refinement stage removes no cell: again nothing changed (1 newborn). Before D55 the same compressed run removed a connectome cell (`structure_changed/pruning`), which shifted every later row and column. Male CNS (final, 900 steps): no sign, value or presence changed in any matrix (recurrent 1,081,920 synapses, 229,754 above 1.0, largest 93.9), nor in its compressed run (2 newborns).

**R1–R6 (male CNS).** The completion table (`malecns_r1r6/`, D43; reconstruction, not connectome) has 1,767 cartridges with a column (875 left, 892 right). Of the 10,602 R1–R6 terminals they should receive, 1,383 are traced and assigned (495 left, 888 right); 9,219 are reconstructed. Template from 1,364 traced terminals with at least 20 lamina synapses, median synapses per terminal: L1 40, L2 42, L3 10, T1 1, none onto L4, L5, C2, C3 or Lawf. It is not wired into these networks: the lamina is not in them (D37).

**Proposed fleet slots for M7** (simulation_environment `ansible/vars/neuralmimicry-site.yml`; not applied). New network ids, so the current fly brains are archived, not overwritten:

```yaml
AARNN_SLOT_06:
  network_id: drosophila_banc_bio_0
  robot_profile: drosophila_melanogaster_female
  sensor_regex: '^dros_s_(feco|co|hp|cs|brs|tbt|tpt|phm|grn|hal|wingb|teg|abdpp|jo|orn|hrn)_[a-z0-9_]+$'
  actuator_regex: '^MN:'
  expected_sensory: 498
  expected_outputs: 727
  sensory_encoder: drosophila_senses_v1
  motor_decoder: drosophila_mn_muscles_v1
  channel_labels: <staged copy of banc/channel_labels.json>   # = the network's connectome_labels
  inference_interval_ms: 250
AARNN_SLOT_09:
  network_id: drosophila_malecns_bio_0
  robot_profile: drosophila_melanogaster_male
  sensor_regex: '^dros_s_(feco|co|hp|cs|brs|tbt|tpt|phm|grn|hal|wingb|teg|abdpp|jo|orn|hrn)_[a-z0-9_]+$'
  actuator_regex: '^MN:'
  expected_sensory: 502
  expected_outputs: 764
  sensory_encoder: drosophila_senses_v1
  motor_decoder: drosophila_mn_muscles_v1
  channel_labels: <staged copy of malecns/channel_labels.json>
  inference_interval_ms: 250
```

- The sensor regex takes every M3 organ except `eye`; it never matches a legacy `dros_s_<two digits>_` label. The network's sensory nodes are exactly the contract labels; the female network has no node for the 4 male-only channels.
- Output labels are `MN:<type>[:<class>]:<L|R|U>:<body id>`, where the side is the muscle's (the exit nerve's, D52) and `U` is unresolved. The decoder resolves each through `mn_outputs.csv` (label → muscle, DOFs, model units, class), not through the label text: the male CNS ids are short, and leg MNs carry no class token (D42).
- `inference_interval_ms` stays 250 until M6 measures the runner on a soak host: the laptop steps these networks in 135–148 ms on average (p50 112–117 ms, p95 209–227 ms).
- simulation_environment follow-ups: `drosophila_mn_muscles_v1` (load `mn_outputs.csv`; new muscles beyond `kLegMuscleMap`: femur reductor, tarsus depressor/levator, long tendon, the accessory flexors), the abdominal and neck direction tables, and the robot profiles of the two bodies.
- Applied in M7 with one change: the controller matches each regex against the whole label (`std::regex_match`), so `'^MN:'` would match no output; the bindings use `'^MN:.*$'` (D59). The label files are committed in simulation_environment's `webots_world/configs`, so nothing needs staging for them.

### M7 results (2026-12-15, laptop; code only, nothing deployed)

**What a deploy of the simulation_environment PR changes** (`ansible/vars/neuralmimicry-site.yml`, `robot_capabilities.json`, `shared_fleet_neuroworld.wbt`; no other slot changes):

| | slot 06 before | slot 06 after | slot 09 before | slot 09 after |
|---|---|---|---|---|
| network_id | `drosophila_banc_0` | `drosophila_banc_bio_0` | `drosophila_fafb_0` | `drosophila_malecns_bio_0` |
| robot_profile (body) | `drosophila_banc` (`DrosophilaBancRobot`) | `drosophila_melanogaster_female` (`DrosophilaMelanogaster`) | `drosophila_fafb` (`DrosophilaFafbRobot`) | `drosophila_melanogaster_male` (`DrosophilaMelanogasterMale`) |
| sensor_regex | `^dros_s_[0-9]{2}_.*$` | `^dros_s_(feco\|co\|hp\|cs\|brs\|tbt\|tpt\|phm\|grn\|hal\|wingb\|teg\|abdpp\|jo\|orn\|hrn)_[a-z0-9_]+$` | as slot 06 | as slot 06 |
| actuator_regex | `^dros_o_[0-9]{3}_.*$` | `^MN:.*$` | as slot 06 | as slot 06 |
| inputs / outputs | 418 / 48 | 498 / 727 | 418 / 48 | 502 / 764 |
| encoder / decoder | auto (devices) | `drosophila_senses_v1` / `drosophila_mn_muscles_v1` | auto | as slot 06 |
| channel_labels | – | `drosophila_banc_bio_channel_labels.json` | – | `drosophila_malecns_bio_channel_labels.json` |
| inference_interval_ms | 250 | 250 | 250 | 250 |
| fly_eyes | – | false | – | false |

The peripheral-input grants for `webots` swap `drosophila_banc_0` and `drosophila_fafb_0` for the two new ids. Both slots stay in `held_back`. The world places the female at (−5.1, 0, 0.0094) and the male at (−4.6, −0.4, 0.0083), facing her, in the orchard; the dphys worker worlds can import both PROTOs.

**Decoder probe** (`drosophila_muscle_probe mode=probe set=labels`, the tethered Hinge2 variants of both sexes, `NM_FLY_AERO=0`; 8 s warm-up, then per group 3 s on at full excitation and 12 s recovery; logs `probe_f5.log`, `probe_m5.log` in the scratchpad, not kept). Each group is a pool of MNs from the network's own label file, driven through the decoder; the probe records every joint and the muscle torque the decoder puts on each. Pass: no muscle torque outside the group's own joints (below 1e-15 N m; the earlier groups' muscles still decay exponentially and leave about 1e-44 N m), no joint moving outside them beyond max(0.01 rad, 5 × the silent slot's noise) except passive coupling on the same chain, and the own joints moving. Every group passes in both sexes:

| group (BANC n / male n) | joints driven | female peak Δ (rad) | male peak Δ (rad) |
|---|---|---|---|
| lf tibia flexor pool (17 / 15) | lf_fti | +0.859 | +0.858 (passive lf ThC pitch −0.011) |
| rm tibia extensor, FETi + SETi (2 / 2) | rm_fti | −0.734 | −0.737 |
| lh tarsus depressor (5 / 1) | lh_tita | +0.711 | +0.736 |
| rf trochanter flexor pool (8 / 7) | rf CTr pitch, roll | −0.759, +0.360 | −0.768, +0.380 (passive rf FTi +0.013) |
| MN9, left and right (2 / 2) | rostrum, haustellum | +1.380, +0.706 | +1.376, +0.706 (neck pitch +0.010, the head's reaction) |
| b1, right (1 / 1) | right wing envelope | activation 1.0, no joint (power silent) | the same |
| U-side and neck MNs (5 / 5) | none | nothing moved, no torque | the same |

The female's and male's joint excursions match because the male is Froude-similar; his muscle torques are the female's × r⁴ (lf tibia flexor pool 2.51 against 4.19 µN m model, ratio 0.599). No torque reached a joint's rating (0 clamped steps).

**Step cost** (`mode=cost`, free-standing body, senses on, eyes off, `level=1` excitation cycling through the outputs; median / p95 ms per 32 ms agent step, the mean of two alternating rounds, logs `cost_*_r{1,2}.log` in the scratchpad; laptop under load 4.6, one Webots job at a time, the soak-worker container limits of `run.sh`; Hinge2 bodies):

| run | female | male |
|---|---|---|
| decoder on, all 727 / 764 MNs (`set=labels`) | 15.6 / 19.6 | invalid: the body went NaN |
| decoder on, with aerodynamics (`NM_FLY_AERO=1`) | 18.4 / 22.1 | invalid: the body went NaN |
| PD stand, muscles silent, decoder loaded | 15.8 / 18.9 | 14.1 / 17.3 |
| M3 baseline: the 21 M2 MNs, senses on | 14.0 / 17.7 | – |
| M3 baseline, PD stand | 15.2 / 18.9 | – |

The decoder adds about 1.6 ms in torque mode (15.6 against 14.0) and 0.6 ms on the PD stand. Aerodynamics add 2.8 ms while the wings are powered: `apply_aero` still reads the thorax velocity and orientation untracked every step (M3 finding; a follow-up). Scaled by the 13 December soak-host ratio (2.1–2.6×), the female with the decoder and aerodynamics comes to 39–48 ms, over the 32 ms budget; M6 measures it on a soak host before slot 06 leaves `held_back`.

**The male body goes NaN** (found in the cost runs; root cause and engine fix below). In both male decoder runs every solid of the fly became NaN between 1.25 and 20 s, and with aerodynamics on the probe (which runs the controller's body layer) then logged 19,704 "`wb_supervisor_node_add_force_with_offset()` called with a NaN value" errors. The female never did. Isolated with a debug build of the probe (`NM_DBG_MASK`), a supervisor tracing every PROTO solid by its DEF name every 8 ms, and a physics plugin reading the ODE bodies, joints and contacts (scratchpad `proj_dbg`, `hp/`, not kept):

- It is the body, not the decoder: with every muscle torque masked to zero, the passive male goes NaN after 2–25 s in 5 of 5 starts (four yaw, roll and pitch offsets, drop heights up to 3 mm). The female passes the same 5 starts for 45 s.
- It is not the Hinge2 default: the male written with `--hinge-pairs`, byte-identical to main's male PROTO, also goes NaN (2.0 s). The male body has been on main since M1c (D30); M7 is the first to run it free-standing and silent for long.
- It is size: the female generated at the male's size (`--scale 7.04`) also goes NaN (6.7 s), with the same contacts.
- It starts from rest, within one 8 ms step. The 8 ms before, every joint turned slower than 3 rad/s, every body slower than 0.4 rad/s and 3 mm/s, and every muscle torque and joint force was small. Then all 45 bodies and every joint force were NaN at once. ODE logged no LCP error, and the collider returned finite contacts with unit normals (5 floor contacts: 4 tarsi and the rostrum).
- Every NaN came with the fly lying on its abdomen and rostrum (the proboscis on the floor at its retraction stop) and its tarsi touching and leaving the floor. Without the rostrum's or the abdomen's collider it ran 45 s without a NaN, in one run each.
- Not cured by: 4 ms `basicTimeStep` (NaN at 2.2 s), the world CFM 1e-4 (17.5 s), contact softCFM 1e-4 or 1e-6 (2.3 s, 11.3 s), an inertia floor of 2e-13 kg m² on every body (3.3 s), a neck link ten times heavier (10.6 s), or a two-sphere rostrum collider (14.5 s, 9.3 s; one of three settings survived).

So the failure is configuration-triggered inside ODE's `dWorldStep` (the Dantzig LCP solver, which reports only some failures), and a smaller body reaches the trigger; it is not a time-step margin. Locating it needs NaN checks inside the fork's `step.cpp` and `lcp.cpp` (engine work in neuralmimicry/webots). A body-side cure must keep the head, proboscis and abdomen touching the ground.

**Root cause and fix (engine, D60).** Found with an instrumented libode built from the fork at `nm-r2027a-acoustics-3` (branch `diag/ode-nan-trace`, opt-in `NM_ODE_NANCHECK=1`). It checks the island for non-finite values at every stage of `dInternalStepIsland` and dumps the first failing LCP. Then the dumped LCP was replayed through `dSolveLCP` outside Webots.

- The first non-finite value is the LCP solution itself, at island step 261 (2.09 s), from rest. Every input was finite: J, c, cfm, the inverse inertias, the forces, the velocities, A and the right-hand side.
- The island has 45 bodies (0.51 mg to 0.16 g, principal inertias down to 1e-14 kg m²) and 93 joints (30 hinges, 14 Hinge2, 44 AMotor springs, 5 floor contacts), so 280 LCP rows. Of these, 264 are unbounded, 5 are contact normals, 10 are friction rows and 1 is the stop of the head–rostrum joint (head 42 mg, rostrum 6.4 mg; the proboscis on the floor at its retraction stop). The diagonal of A spans 2.7e4 to 1.2e14; the largest entries are the front-leg tarsal hinges at the 0.51 mg mass floor.
- The problem is well posed: A is positive definite (condition 1e7 after Jacobi scaling). A dense solve of the same LCP gives finite forces (contact normals 0.67–0.94 mN).
- The solver's own path fails:
  - When the rostrum stop row (diagonal 2.4e11) leaves the active set, `dLDLTRemove` updates the factorization 37 % wrong: the next Schur complement is 24,629 where the true value is 18,029.
  - At the next removal, a friction row, the factorization turns indefinite. The step length becomes NaN, which the solver's `s <= 0` guard does not catch, and every force comes back NaN without an error message.
- The update had two unit constants that ignore the matrix scale: the removed row was replaced by a diagonal of 1, and `dLDLTAddTL` split the rank-2 update with a unit vector, so terms of order |a|² cancel to leave order |a|.
- The fix (neuralmimicry/webots#8, 14ee6ef9) uses the row's own diagonal and the split c = |a'|, which makes the two rank-1 terms orthogonal. It is exact in exact arithmetic, so other bodies get the same answers to rounding.
- On the dumped LCP the fixed solver matches the dense solution to four digits. It still matches with the stop row rescaled by 1e-3 to 1e5 and the unbounded rows by 1e-2 to 1e2, where the released solver returns NaN for 9 of the 23 problems.
- The fork's new physics test (`ldlt_remove_scaling.wbt`, 12×12 matrices with diagonals spanning up to 1e16) fails with the released libode (7 of 60 updated factorizations lose positive definiteness) and passes with the fix (scaled error ≤ 4e-16).

Why size matters: A grows as 1/m and 1/I, and at r = 0.88 the male's inertias are r⁵ = 0.53 of the female's, with more parts on the 0.51 mg floor. A body gets more of the large entries the solver cannot update, and the female sits near the same limit (at the male's size she failed too).

**Runs after the fix** (local copy of the `nm-r2027a-acoustics-3` install with the fixed libode swapped in, on the runtime image with the soak-worker limits of `run.sh`; `basicTimeStep` 8; passive = every muscle torque masked to zero, aerodynamics off, 45 s):

| run | released libode | fixed libode |
|---|---|---|
| male, passive, 5 starts | NaN in 5 of 5 (start 0 at 2.09 s on this install) | no NaN in 5 of 5; z at the end 3.16–3.19 mm |
| female, passive, 5 starts | no NaN in 5 of 5 (the runs above) | no NaN in 5 of 5; z at the end 3.58–3.76 mm |
| female at the male's size (`--scale 7.04`), passive | NaN at 6.7 s | no NaN; z at the end 3.17 mm |

The probe's `fell_at_s` (tilt over 30° or NaN) fires in some passive starts of both sexes. This is the limp body landing at a roll or pitch offset; its tilt stays at 28–36°, as in M1's passive sag.

Decoder-on step cost (`mode=cost`, `set=labels`, `level=1`; median / p95 ms per 32 ms agent step; two alternating rounds of the fixed and released libodes; laptop load 4.6–6.0):

| run | fixed libode | released libode |
|---|---|---|
| female, decoder on | 15.2 / 19.3 | 14.8 / 19.0 |
| female, decoder on, aerodynamics | 16.6 / 21.1 | 17.2 / 22.0 |
| male, decoder on | 14.0 / 18.5, no NaN | invalid: NaN at 1.25 s, both rounds |
| male, decoder on, aerodynamics | 14.8 / 20.7, no NaN | invalid: NaN at 4.9 s, both rounds |

The fix costs nothing measurable: the female's differences are run-to-run noise. Each fixed run gave identical end states in both rounds.

With the decoder cycling every output and aerodynamics on, the male flipped onto his back at 2.2 s (tilt 164° at the end, 9 mm drift at real scale), with every value finite. The female tipped to 33–37° and stayed upright. Both lack flight control (the haltere loop, M5), so this is not taken as a fault; recheck it in M5 when flight is closed-loop.


**Tests.** simulation_environment `make test` (`-Wall -Wextra -Werror -pedantic`, against aarnn_rust main's headers): 194,826 fly checks (M3: 22,890). New for M7: `kMnOutputs` against both CSVs (order, labels, every field); label parsing (with and without a class token, short male ids, malformed labels); the decoder's counts per effector and inert reason for both networks, one decoder for both sexes; each MN alone drives only its own muscle on its own side (leg, tarsal, wing class, proboscis class; inert MNs nothing), for all 1,491 MNs; the population code (shares sum to 1 per pool, FETi 0.9 / SETi 0.1 in BANC and 0.5 / 0.5 in the male, one MN of the 17-MN lf tibia flexor pool gives 1/17 of the pool's torque, the whole pool stays within the muscle's peak force, the 8 lf long-tendon MNs reach the tarsal unit, each MN3 pool of either size gives the class's full drive); the male layer (torques the female's × r⁴, his own tarsal springs, his own torque ratings, proboscis units, hover frequency, and lift 0.9–1.3 body weights with trim for both sexes). Nine mutants of the decoder (U side driven, shares not normalised, male force ratio dropped, levator sign flipped, proboscis pool ignored, wing side swapped, male proboscis units or hover beat taken from the female, tarsal unit on the wrong leg) each make a test fail. `check_shared_world_contract.py` passes and fails on six broken fly bindings (literal `^MN:`, the legacy sensor regex, a wrong count, the male labels on the female, a wrong decoder, a string `fly_eyes`). The content, dphys world, rollback, py_compile, dphys unit (167) and keepalive checks pass. Parity: every file M7 copies matches aarnn_rust; the 15 legacy files that diverged at simulation_environment's R2027a conversion still differ (unchanged). aarnn_rust: generator `cargo test` 9 tests (new: Hinge2 and hinge pairs expose the same devices), clippy and rustfmt clean.

**Open, for the owner or later milestones:**
- **Slot 09 needs the engine fix** (D60). The male body's NaN is fixed in neuralmimicry/webots#8. Slot 09 can join the distributed world once a fork release with #8 is pinned (coordinator). The revert of its dphys drop is staged in simulation_environment `feat/fly-m7-slot09-return` for that change, and swarmhpc's `webots_dphys_drop` follows. He leaves `held_back` when the owner accepts his pace. The female at the male's size passes with the fix too, so slot 06 also wants the fixed engine.
- Neck (49 BANC, 33 male MNs) and abdominal (57, 76) direction tables, and the femur reductor's direction (34, 20): inert until tabled.
- 111 BANC and 182 male MNs with an unresolved side (D52), among them 8 male DLM MNs: flight power is a mean over the power MNs and acts on both wings, so these could drive power without a side. Owner call (D52).
- FETi/SETi identity of the male's two "Ti extensor MN"s (equal shares until typed).
- The orchard has no `nm_substances` surfaces yet, so the flies cannot taste or feed there (the M5 arena brings fruit and droplets).
- Rate coding: at most one output spike per frame (D58).
- The soak-host step time (M6) before the slots leave `held_back`. Measured (M6 results): inside the 32 ms budget on qc03 and sm01 with the eyes off, as the slots are bound; the eyes are over it (owner call).

### M6 results (2026-12-15, qc03 and sm01; nothing deployed)

**Hosts.** Note which is which:
- qc03 is aarch64: a Qualcomm Falkor with 46 cores. It ran on the arm64 worker image `sha256:cdf312dd…0462`. During the runs it also carried Gail job 5400 and llama-server, at load 14–21.
- sm01 is x86_64: two Xeon E5-2620 v4. It ran on the amd64 worker image `sha256:d99bd43f…d9e374`. It was at load 9–11 (a Gail job and a CI build), and about 3 for the eye-period runs.

Both images are `nm-r2027a-acoustics-4` builds from simulation_environment 944def7e.

**Setup.**
- **Fleet runs.** The fly runs the fleet controller `nm_api_robot_controller` from the worker image (sha256 a33ed0a8… amd64, d3938fd5… arm64). The slot 06/09 bindings match the site profile (`drosophila_senses_v1`, `drosophila_mn_muscles_v1`, 250 ms inference interval).
- **Stub API.** A stub AARNN API answers inject and activity. In each frame every output index spikes with probability 0.25, which is 182 of the female's 727 outputs and 192 of the male's 764. The connectome MN decoder therefore drives every muscle, the wings included. "Bound, silent" is the same binding with no output.
- **Eyes and aerodynamics.** The eyes are switched by the binding's `fly_eyes`, aerodynamics by `NM_FLY_AERO`.
- **PD stand.** Measured with `drosophila_muscle_probe` (`mode=cost pd=1 senses=1`, all 4824/4828 sense channels), built in the amd64 devel image `sha256:779330dc…`. sm01 only.
- **Container.** The deployed worker's limits (`worker.container.j2`): `--cpus=2` (a CFS quota, so the container still sees every host core), `--memory=3g`, nice 10, inside a systemd-run MemoryMax scope. Also `--network=none` and `--mode=fast`.
- **World.** One fly on a flat 4.8 m floor, auto-disable off, `basicTimeStep` 8.
- **Timing.** `fly_probe` gives ms of wall time per 32 ms agent step over simulated 5–35 s. Two runs per variant, alternated. Logs are `res/{qc03,sm01}/` in the scratchpad (not kept).

**Step cost** (median / p95 ms per 32 ms agent step, the mean of two runs; budget 32 ms):

| variant | qc03 female | qc03 male | sm01 female | sm01 male |
|---|---|---|---|---|
| bound, silent | 20.5 / 29.4 | 19.4 / 26.4 | 16.3 / 22.8 | 16.1 / 18.9 |
| decoder driven | 20.4 / 26.7 | 20.3 / 28.5 | 16.4 / 19.3 | 16.2 / 18.8 |
| decoder + aerodynamics (**the slot binding, eyes off**) | 21.7 / 29.5 | 17.3 / 24.0 | 18.1 / 21.7 | 14.1 / 17.2 |
| decoder + eyes | **41.1 / 58.7** | **50.0 / 62.7** | 28.7 / **44.1** | 28.8 / **41.5** |
| decoder + eyes + aerodynamics | **32.4 / 55.2** (48 m floor) | 31.1 / **47.9** | 24.2 / **37.2** | 22.4 / **33.7** |
| decoder + eyes, `LP_NUM_THREADS=2` | **38.0 / 47.0** | **45.3 / 54.4** | 28.6 / 31.7 | 29.0 / **32.2** |
| decoder + eyes + aerodynamics, `LP_NUM_THREADS=2` | 32.0 / **45.5** (48 m floor) | 31.8 / **40.9** | 23.0 / **33.0** | 22.0 / 24.7 |
| PD stand (probe), eyes off | – | – | 17.8 / 19.1 | 16.4 / 18.1 |
| PD stand (probe), eyes on | – | – | 30.0 / **44.3** | 30.3 / **43.8** |
| probe, every MN cycled, eyes off / with aerodynamics | – | – | 18.1 / 20.9; 19.7 / 23.3 | 17.5 / 20.7; 16.1 / 20.9 |

- **Eyes off.** As the slots are bound, every variant is inside the budget on both hosts. The worst single-run p95 is 30.1 ms (qc03, male, decoder driven), and qc03 carried a Gail training job throughout.
- **Decoder.** It costs nothing measurable: the silent and driven runs are the same.
- **Aerodynamics.** They add 1.3–1.7 ms for the female. The male gets cheaper, because with powered wings and no flight control he flips onto his back, with fewer contacts.
- **Stability and memory.** No run produced a NaN. The container peak was 0.31–0.59 GB against the 3 GB cap.
- **Laptop ratio.** One laptop run of the same image (female, decoder and aerodynamics) took 14.9 / 18.5 ms. That puts sm01 at about 1.2× the laptop and qc03, under load, at about 1.5×. The 13 December soak-host ratio of 2.1–2.6× came from the legacy fly and does not hold for this body.

**The eyes are over budget**: on median and p95 on qc03, and on p95 on sm01. They add 20–30 ms per agent step on qc03 and about 12 ms on sm01. The container's cgroup `cpu.stat` shows where the time goes:

| | eyes off | eyes on, default | eyes on, `LP_NUM_THREADS=2` |
|---|---|---|---|
| CPUs used | 1.1 | 1.8 (at the quota) | 1.2–1.3 |
| CPU per agent step, qc03 | 31 ms | 87 ms | 61 ms |
| CPU per agent step, sm01 | 24 ms | 65 ms | 39 ms |
| 100 ms periods throttled | 2 % | 67 % qc03, 44 % sm01 | 1 % |
| system time per run | 2–3 s | 17–30 s | 3–6 s |

- **llvmpipe starts 32 render threads in a 2-CPU container.** It sizes its pool from the host's cores, capped at 32, not from the CFS quota; 32 llvmpipe threads were counted in Webots on qc03.
- **`LP_NUM_THREADS=2` fixes the throttling.** Throttling and the system time disappear, and the CPU per step falls by about 30 %. The p95 on sm01 falls from 41–44 to 32 ms. `LP_NUM_THREADS=1` is worse than the default. The coordinator has added `LP_NUM_THREADS=2` to the dphys worker environment in swarmhpc.
- **What remains is mostly serial.** It is the physics thread plus the two renders. More CPUs per worker would not bring qc03's eyes under 32 ms.
- **Cost depends on what the eyes see.** A fly standing with its head pitched at the floor costs most. One lying on its side or back costs least. Flat-floor figures are therefore a lower bound for the orchard.
- **Longer eye period: measured, not proposed.** A 64 ms eye period with `LP_NUM_THREADS=2` gave a mean of 34 ms on qc03 and 22–23 ms on sm01. Photoreceptors sampled every 64 ms model time are much slower than fly vision, so this would be a step away from biomimicry.

**Eye sampling at a lower render resolution.**

*How the controller pools pixels.* `fly_senses_io.hpp` `build_pool`:
- Each eye is one planar camera, 225 × 256 pixels, with a 2.687 rad horizontal field of view.
- Each of the 721 ommatidia pools the pixels within 2.5 σ of its optical axis, with Gaussian weights. The FWHM is 4.5°, the acceptance angle.
- Pixel pitch in a planar projection grows toward the image centre. It is 2.2° at the centre and 0.11° at the outermost ommatidium axes, so the central ommatidia set the resolution.

*At 225 × 256 (now).* Every ommatidium has at least 2 pixels inside its FWHM (median 21), 14–93 pixels in its pool, and an effective pixel count of at least 8.7 (that is, 1/Σw²).

*At half resolution (113 × 128).*
- 104 of the 721 ommatidia have fewer than 2 pixels inside the FWHM, and 8 have none.
- 110 have an effective count under 4.
- These are the ommatidia whose axes lie within 44° of the camera axis, where a pixel would be 4.4° wide, as wide as the acceptance angle.
- Their input would then depend on where edges fall within a pixel, and would flicker as the image moves.

*At three-quarter resolution (169 × 192).* 17 ommatidia, 7–20° off axis, fall under 2 pixels inside the FWHM. Every ommatidium keeps an effective count of at least 4.

So halving the render resolution would change what about a seventh of the photoreceptor neurons receive; it is not neutral. The periphery is oversampled by up to 20×. Fewer pixels with the same neural input would need a different camera geometry: several narrower cameras per eye, or a projection with even angular pitch. That is engineering work whose render cost is not yet measured. Owner call, with the eyes off in the bindings until then. Neither network has eye channels yet (D37).

**Cross-arch handoffs** (second attempt; first attempt under Progress):
- **Setup.**
  - The coordinator ran from simulation_environment 944def7e on sm01. It used balanced placement, swap handoff, and the host policy with sm01 enabled.
  - w0 ran on sm01 (amd64) and w1 on qc03 (arm64). Both used their worker images with `--network=host --cpus=2 --memory=3g`, real-time mode, and the dphys agent from the same commit.
  - One female fly started on w1 in a worker world made by `make_worker_world.py --keep-controller`. It ran the real fleet controller against a stub API on each host.
  - A driver drained the fly's owner four times through `/drain`: w1 → w0 → w1 → w0 → w1.
- **Result.** 4 `migrate_done`, 0 `migrate_abort`, 0 `swap_fallback`, 0 recoveries.
- **Timing.**
  - Each handoff took 518–609 ms of wall time: export 8–29 ms, import 17–30 ms.
  - The first swap onto w0 imported a prebuilt replica (995 ms); later swaps reused parked replicas.
  - Each source's controller exited cleanly on request and acknowledged it (31–44 ms).
- **Pose.** The adopted position is within 0.02–0.08 mm (model scale) of the exported one.
- **Clocks.** On three swaps, adoption came 32–128 ms of world time after the export. On the first, the adopting worker's clock was 832 ms behind the source's, right after its replica import, inside the coordinator's lag cap.
- **Controller restarts.** The fleet controller started once on its target for every handoff: w0 twice, w1 three times including the start. Each restart reconnected to the network binding.
- **Memory.** Sampled every 0.5 s.
  - w0 (amd64) stayed at 331–333 MiB and w1 (arm64) at 538–576 MiB.
  - In the 10 s after each adoption, the adopting worker rose by at most 26 MiB.
  - `oom_kill` stayed 0 on both, against the 3 GB cap.
- **Pace.** Both workers held real-time pace, 0.95–1.0, between handoffs.

The 14 December swap OOM (the legacy fly) did not recur with the new body. This was two workers and one fly, not the soak topology.

### Per-individual eye lattices (2026-12-19, laptop)

Each complete fly import now has its own eye: one ommatidium per cartridge
column of its connectome, laid out retinotopically
(`crates/aarnn-connectome-import/src/eye_lattice.rs`). The import used to
match its medulla columns one-to-one to the generic 721-ommatidium eye by
standardised distance. That kept the global layout but scrambled
neighbourhoods: neighbouring columns' ommatidia were p95 9.4 spacings apart
on the BANC right eye and 2.3-3.3 on the male CNS.

- **Lattice.** A cartridge column holds R7/R8 or L1/L2/L3. Columns the
  generic match paired keep that id; other cartridge columns get ids from
  721 up. Axes come from a cubic map of the column's hex coordinate (male
  CNS) or sheet position (BANC), fitted to the matched generic axes. The
  spacing comes from the eye's outline. Then five smoothing passes over
  the neighbouring columns and a relaxation on the sphere.
- **BANC column positions.** BANC assigns no hex columns. A column's
  position is the per-axis median of its medulla cells' points (Mi1, Tm1-4,
  Tm9, Tm20, Mi4, Mi9, L5). The sheet frame comes from all L5 cells of
  that side, which are typed across both optic lobes. Against the
  synapse-ranked neighbours, these positions agree for 73 % of pairs on the
  right; Mi1 skeleton roots alone agree for 38 %.
- **Neighbouring columns.** Male CNS: the six hex neighbours. BANC: the six
  columns with the most synapses x exp(-(d/3s)^2), kept when both columns
  list each other.
- **Check.** The import maps columns by each ommatidium's anchor id. It
  fails if neighbouring columns' ommatidia are p95 over 1.6 spacings apart
  (`vision::RETINOTOPY_P95_LIMIT`). `tests/eye_lattice_files.rs` checks the
  same on the committed lattices.
- **Channels.** The eye groups take one channel per lattice ommatidium in
  the contract's pattern `dros_s_eye_{l|r}_{id}_{r16|r7|r8}`. New
  ommatidia get the R1-R6 template (D43). The report counts them under
  `eye_channels_beyond_the_contract_eye`.

| Eye | Ommatidia | New ids | p95 (spacings) | Spacing |
|---|---|---|---|---|
| male CNS left | 883 | 162 | 1.29 | 4.42 deg |
| male CNS right | 882 | 161 | 1.27 | 4.36 deg |
| BANC right | 874 | 153 | 1.48 | 4.28 deg |
| BANC left | 721 (generic, fallback) | 0 | 8.44 (not enforced) | 4.24 deg |

**BANC left is kept generic.** The data do not support a left lattice:

- Mi1 types 558 columns, against 878 on the right.
- A column shares a median 60 synapses with its best partner column and 10
  with its sixth (right: 391 and 128).
- 40 % of the listed neighbour pairs are one-sided (right: 18 %).
- Positions and synapses agree on 24-43 % of left neighbours.
- A left eye seeded with the right eye's mirror image, with the 558 columns
  matched on the whole L5 sheet and the uncolumned ommatidia left where the
  mirror puts them, failed the check at p95 2.5 spacings.

The reason is in the lattice file (`summary.fallback`). The import maps the
left eye by its anchors and reports its retinotopy without failing.

Regenerated networks, in `target/complete-eye/` of this worktree. Every
neuron and connection is kept, and retention is 100.000 % in every
category:

| Network | Neurons | Connections | Synapses | Sensory channels | Eye channels | sha256 |
|---|---|---|---|---|---|---|
| BANC v888 | 188,508 | 13,620,865 | 42,309,621 | 5,657 | 4,785 | `064f9b7f44428b1855882c587aaa42b2b2f199f88a677a318dc96062b5ef4e57` |
| male CNS v1.0 | 211,577 | 26,028,386 | 125,365,933 | 6,153 | 5,295 | `efd191d302aa0fd4538235caaae4b04af22bb8794dcd2bd2887903ec8b51635a` |

Regenerate a lattice (BANC; the male CNS takes `--kind male-cns`, `--nts`,
its weights and `--individual malecns_v1`, with no `--keep-generic`):

```bash
aarnn-connectome-import eye-lattice \
  --config configs/connectome/drosophila_banc_bio.toml --kind banc \
  --meta banc_888_meta.feather --edges banc_888_edgelist_simple_v3.feather \
  --channels docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv \
  --generic tools/fly-pair-mujoco/lattice/drosophila_eye_lattice.json \
  --individual banc_v888 --keep-generic 'left=REASON' \
  --out tools/fly-pair-mujoco/lattice/drosophila_eye_lattice_banc_v888.json
```

`--mirror left` seeds the left eye with the mirrored right eye. The bio
configs name the individual lattices.

**Open.**

- BANC has no pale/yellow R7/R8 typing, so new BANC ommatidia draw pale at
  the generic fraction.
- The Webots and simulation_environment fly bodies still have 721 facets.
  Ids 721 and up get channels in the network but no light until the bodies
  use the individual lattices.

## Validation and acceptance

- **Biomimicry audit.** A script lists every output and its muscle, joint and direction, and every input and its sense organ. It fails if any output has no muscle, any device or sense organ has no neuron, any body motion has a non-neural source, or feeding or ingestion happens without MN activity.
- **Life-likeness.** The anatomy checklist renders, plus the owner's review of the renders.
- **Physics.** At most 32 ms per agent step for one fly on a soak worker. Stable for 24 h in the soak world, with no ODE errors and no memory growth.
- **Behaviour.** The M5 tests beat the shuffled controls.

## Rollout, compatibility and rollback

New names (`DrosophilaMelanogaster`, `network_drosophila_*_bio.json`) sit beside the current ones. A deploy of the M7 code changes slots 06 and 09 only (table in the M7 results) and leaves both in `held_back`; slot 06 leaves it after the M6 soak-host cost, slot 09 not before the fleet runs a fork release with the NaN fix (D60). Rollback means switching the world/config back to the current PROTOs and networks, which are archived and not deleted. The fleet switch is an Ansible change, applied in a quiet window, with the NAO and Gail links checked around it.

## Risks and mitigations

- **Physics cost.** M1 measured 10.7–12.5 ms per agent step on the laptop with the motors in torque mode, and 25 ms in position hold (see M1 results). The hinge pairs of D18 raise this: 22–23 ms in torque mode and 45 ms in hold on the laptop (M2 results), about 1.6× the Hinge2 body in the same session. At the 13 December ratio of 2.1–2.6× for the soak hosts that is about 47–60 ms, over the 32 ms budget. Measured in M6 on the Hinge2 bodies with the decoder and aerodynamics, eyes off: 21.7 / 29.5 ms (female) and 17.3 / 24.0 ms (male) on qc03, 18.1 / 21.7 and 14.1 / 17.2 ms on sm01, inside the budget; the soak hosts run this body at about 1.2–1.5× the laptop, not 2.1–2.6× (M6 results). Keep the motors in torque mode once the muscles drive them (M2); do not leave a fleet fly in position hold. If a soak host misses the budget, options in order:
  1. Fix the Hinge2Joint axis-2 stop sign in the Webots fork and go back to Hinge2 joints. Done in the engine (D18): 0.6× the hinge-pair cost in the same session (15.6–16.5 vs 26.5–26.9 ms on a loaded laptop). It applies once the fly runs on the fixed Webots release; the soak-host figure still comes from M6.
  2. Fewer passive tarsal joints.
  3. A two-DOF ThC.
  4. A sparse tree solver in the Webots fork (engine work).

  The M1c proboscis adds 36 rows in torque mode and costs about 1.2× in the silent body (M1c results).

  The M3 senses add little without the eyes: +1.2 ms under `mode=cost` and +0.2 ms on the PD stand, on 10.8 / 12.8 ms in the same session. The eyes add 5.7–9.7 ms: two software-rendered cameras every 32 ms (M3 results). Scaled to the 15.1 / 16.6 ms M1c + hinge2 baseline, that is about 16.3–16.7 ms without the eyes and 24.7–29.0 ms with them. A soak host at 2.1–2.6× would miss the budget with the eyes on, and probably with them off too, because the hinge2 body alone scales to 32–43 ms. The eye fallbacks, in order: half the camera resolution, a longer eye period, then eyes off (owner call, M3 results). Measure on a soak host in M6.

  M6 measured the eyes over budget on qc03: 41–50 ms median and 55–63 ms p95 standing. On sm01 they are inside on the median (29 ms) but not on p95 (41–44 ms).
  - **llvmpipe.** It started 32 render threads in the 2-CPU worker container and was throttled in 44–67 % of CPU periods. `LP_NUM_THREADS=2` removes that and brings sm01's p95 to 32 ms. Done in swarmhpc by the coordinator: the dphys worker environment sets it.
  - **What is left on qc03 is serial.** It is physics plus two renders, 38–45 ms median, so more CPUs per worker would not fix it.
  - **Half resolution is not neutral.** 104 of the 721 ommatidia, those within 44° of the camera axis, would pool fewer than 2 pixels inside their acceptance angle (M6 results).
  - **A longer eye period is not proposed.** It would sample the photoreceptors far slower than a fly's.
  The eyes stay off in the slot bindings (`fly_eyes: false`). Options for the owner: a camera geometry with even angular pitch, which keeps every ommatidium's pixels with fewer rendered (not yet measured); eyes only on hosts that fit them; or eyes off until the networks have eye channels (D37).

  `basicTimeStep` changes only with the owner's approval.
- **Scale effects.** A scaled-up fly is not dynamically identical to a real one. D3 keeps real density and Froude-scales torques, stiffness and damping, so gravity, inertia and passive forces keep their real ratios and only the time scale stretches (√8 ≈ 2.8×). The proprioceptive and muscle time constants in M2/M3 must be stretched by the same factor, or the model's reflexes will run fast relative to its body. This is documented as a known approximation (D3).
- **Passive collapse.** In M1 the body fell over in 3 s with zero torque. Much of that was the joint springs pulling toward the rig's zero pose (D17); with joint zero at neutral the silent body sags but stays up for 45 s (tilt 26°). Tone still has to come from tonic MN firing (D15): a silent or untrained network leaves the fly sagging, and probes before M4 use the tethered preparation.
- **Wing-beat approximation (D2).** The neurons control amplitude, frequency, deviation and pitch, as real MNs do. The 200 Hz cycle itself is averaged.
- **Haltere loop rate (M5b).** The network sees the body once per 32 ms agent step, about 11 real-fly ms after the √8 stretch. The haltere-to-steering reflex in a fly takes 3–5 ms, so free-flight stability may be out of reach at the current cadence. A cadence change needs the owner's approval; it is not made in this plan.
- **Male CNS connectome (D4).**
  - R1–R6 photoreceptors are largely missing (about 893 right and 501 left, against roughly 6 per column with L1–L5 at about 880–900 per side). M4 completes them by type from the column structure and documents them as reconstruction, not connectome. M4 wrote the completion table (D43); it is wired with the optic lobe, which needs the sparse backend (D37).
  - Only 40 % of connections have both partners proofread.
  - 15 % of VNC sensory and efferent neurons are unmatched to MANC.
  - BANC cross-references point to male CNS v0.9, not v1.0.
  - No ocellar photoreceptor type was found (unverified).
- **Taste and feeding gaps.** The proboscis does not reach the floor from the NeuroMechFly standing pose (M1c results). Decided: no anatomy change; M3b gives the arena raised food drops of realistic height, and lowering the body or pitching the head is left to learning. No verified EC50 values or adaptation constants for the GRN dose–responses; no high-salt, acid or carbonation labels in BANC; no ovipositor GRNs; the AKH cells, gut and crop muscles lie outside the volume, so crop and haemolymph state are a body model. The wing-margin taste bristles (BANC: 304 `wing_margin_taste_bristle_gustatory_neuron`, 290 `wing_margin_bristle_neuron`) have no channels in `drosophila_senses_v1`: the wings are kinematic with no collider, so nothing can touch them; they need a wing collider and new table rows together (owner decision). Labellar contact chatters: the bumper lobes rock on a surface and the labellar bristles report each new touch (M3 results); a force-sensing lobe would need D32 revisited.
- **Swap OOM.** The 14 December soak found two out-of-memory kills of an amd64 worker (3 GB cap), about 3 s after a fly was swapped onto it. Root cause pending. Re-test with the new body in M6.
  M6 re-tested it with the new body, one female fly and two workers: w0 amd64 on sm01, w1 arm64 on qc03, each with a 3 GB cap.
  - Four swap handoffs, w1 → w0 → w1 → w0 → w1, all `migrate_done`, with no abort and no fallback.
  - Memory: 331–333 MiB on w0 and 538–576 MiB on w1. Each adoption added at most 26 MiB within 10 s, and `oom_kill` stayed 0.
  - Positions were continuous to 0.08 mm. Every source's controller exited cleanly, and every target's controller restarted.
  The OOM did not recur. It was a legacy-fly finding until the soak topology (two flies, the orchard, the ecology supervisor) shows otherwise (M6 results).
- **Drive depends on host speed (D56).** The fleet controller's frames follow a wall-clock inference interval, so the simulated time between two network frames shrinks on a slow host, and grows on a fast one.
  - In M6 the same stub output drove the female harder per simulated second on qc03 than on sm01. With aerodynamics and the eyes she flew off a 4.8 m floor in two qc03 runs, and never on sm01.
  - A trained network would see its body's time base change with the host it is placed on, and change again after each cross-host handoff.
  - Recommendation: frames on simulated time in the fleet controller (the D56 follow-up), before learning results are compared across hosts.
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
- 2026-12-14 (M2): Webots joint springs pull toward position 0, not toward the initial `position`. The M1 PROTO wrote the neutral angle as the initial position, so every passive joint relaxed toward the rig's zero pose (overdamped, τ = c/k = 2.8 s, as traced) and the legs came to rest on their stops. This, as much as the lack of tone, is why the M1 passive body fell in 3 s (D17).
- 2026-12-14 (M2): Webots Hinge2Joint applies its axis-2 stops with the opposite sign to its axis-2 angle: a joint pushed past an axis-2 stop runs away with an e-fold time of 0.04 s (the stop ERP over the step) and parks near π. Mirroring the stop values moves the run-away to the true bound. The M1 joint test (D5) never pushed a joint into an axis-2 stop. It affected every ThC pitch, every CTr roll and the neck pitch (D18).
- 2026-12-14 (D18 follow-up): The axis-2 stop bug is in Webots' copy of ODE. `dxJointHinge2::getInfo1()` tested `limot2` against `measureAngle2()`, which increases in the opposite direction to the axis-2 row that `addLimot()` adds and to `dJointGetHinge2Angle2Rate()`. Upstream ODE never limits axis 2, so the sign was never checked. The fix tests the limit against `-measureAngle2()`. `WbHinge2Joint` already placed the stops for that convention. A second bug: Webots pre-estimated the axis-2 position from the rate with the wrong sign, so above about 1.7 rad per step the position jumped by 2π. That never happens in the fly.
- 2026-12-14 (M2): Hinge pairs instead of Hinge2 joints add 78 ODE rows (252 → 330 in torque mode) and cost about 1.6× in the same session (silent torque mode 23.4 vs 14.4 ms). The muscle layer adds nothing measurable.
- 2026-12-14 (M2): The musculoskeletal model's activation constants (0.1 and 0.4 ms) are 100× faster than MuJoCo's default and not physiological; Drosophila-derived constants are used instead.
- 2026-12-14 (M2): In the musculoskeletal model the sternal anterior rotator acts mainly on ThC yaw and moves the coxa tip medially; its anterior component is small.
- 2026-12-14 (M2): The NeuroMechFly wing is about 12 % smaller in area than Fry et al.'s measured wing (1.89 vs 2.16 mm²); at free-hover kinematics it lifts 0.92 body weights against about 1.26 for Fry's wing.
- 2026-12-14 (M2): Aerodynamic force at real air density on the scaled geometry scales as S³, like weight, so lift/weight is preserved, but the Reynolds number grows as S^1.5 (23× at S = 8); the real-fly coefficients are used.
- 2026-12-14 (M1c): A Webots TouchSensor of type "force" or "force-3d" that is a joint endPoint always reads 0. Webots attaches the force feedback only to the fixed joint between a TouchSensor and its parent solid (`WbTouchSensor::createJoint`); a hinge endPoint has no such joint. The supervisor's contact points showed both lobes on the block while the sensors read 0 (D32).
- 2026-12-14 (M1c): The proboscis cannot reach the floor from the NeuroMechFly standing pose: the lowest labellum point is 0.99 mm above the floor at rest, 0.51 mm in McKellar's feeding pose and 0.40 mm with every proboscis joint at its limit (male 0.87, 0.45, 0.35 mm). A feeding fly must lower its body, pitch its head or reach a raised surface.
- 2026-12-14 (M1c): The NeuroMechFly haustellum mesh has no shaft volume: it is a midline fin, like the fins of D10. The shaft is procedural (D28).
- 2026-12-14 (M1c): The silent body now rests on its rostrum. In torque mode with no tone, the M1c body sags nose-down onto the rostrum (in contact on 84 % of steps), then the head, rolls 16° and passes 30° tilt at 34.3 s; the M2 body, whose proboscis was visual only, sags to 26° and stays. With tone (the PD test) both sexes stand level.
- 2026-12-14 (M1c): Fitting Houle et al.'s mean female wing landmarks onto the NeuroMechFly outline needs a linear scale of 1.168: the NeuroMechFly wing is about 17 % longer than Houle's mean female wing, though 12 % smaller in area than Fry et al.'s (M2). The venation follows Houle's pattern, not Houle's size.
- 2026-12-14 (M1c): flybody's retraction stops sit close to the rest pose (rostrum 0.05 rad, haustellum 0.15 rad), so the retractor MNs drive their joints onto the stops. McKellar et al. 2020 report MN2V retracting the rostrum 5° from rest, more than the range allows. D33 lowers both stops by 0.10 rad.
- 2026-12-14 (M4): The dense runner holds about 34 bytes per hidden² entry, not the 12 of the weights and presence counters alone, and every newborn reallocates the whole recurrent matrix and its counters. A single-layer network of DN + AN + the whole VNC (16,000 cells) is killed at 8 GB during load; 12,000 cells peak at about 5.5 GB with growth. This, not the connectome, sets the network size (D35).
- 2026-12-14 (M4): Under the bench's 20 Hz Bernoulli drive the 12,000-cell networks fire at about 140 Hz per hidden cell and 0.3–1 Hz per MN. The 0.05 weight scale came from the T1 leg extract (1,632 premotor cells); a recurrent network seven times larger needs its own calibration (M5).
- 2026-12-14 (M4): Synapses onto afferent terminals, presynaptic inhibition among them, are common in the fly: 250,925 synapses onto the selected afferents in BANC and 537,803 in the male CNS. The runner has no slot for them (inputs take no synapses), so the networks lose afferent gating (D34).
- 2026-12-14 (M4): In BANC v888 Fdg (CB0038) makes only 3 synapses onto Roundup, Rounddown and Roundtree, all in edges below the threshold; the PER chain of the evidence record is therefore not a chain of strong direct links in this release. Sugar GRNs still reach MN9 in 2 hops over kept edges.
- 2026-12-14 (M4): The male CNS selectors of the M3 contract miss some afferents: the maxillary-palp ORNs (ORN_VM7d) enter through MxLbN, not AN; the front-leg hair plates (SNpp45/52) enter through VProN and DProN, not ProLN; no TiTa chordotonal type enters ProLN; the tarsal taste-bristle tactile channels name no male type. BANC v888 annotates no middle-leg taste-bristle tactile neuron. Reported to M3; fixed by M3's typed selectors (D50) except the front-leg TiTa chordotonal organs, which still have no male afferent.
- 2026-12-14 (M4): The greedy coupling fill, seeded with every DN, spends half its budget on central-brain cells presynaptic to DNs (brain → DN synapses are many), which halves the abdomen's and wing's premotor retention. Taking premotor cells first (synapses onto MNs only) fixes it (D35).
- 2026-12-14 (M4): The male CNS has 3,377 R1–R6 bodies, of which only 1,394 are traced (893 right, 501 left), against 1,776 L1 cartridges. Only 1,383 of the 10,602 R1–R6 terminals that the 1,767 cartridges should receive are traced (13 %; 495 left, 888 right); the untraced fragments have no lamina synapse in the significant-only weights (D43).
- 2026-12-14 (M4): Ambiguous and missing classes in the M3 table (commit 31144050 on `feat/fly-m3-senses`, 322 rows; the networks use it byte for byte). (a) Shared classes: the table gives one connectome class to channels the body splits, so 226 BANC groups share 89 afferent pools and 234 male CNS groups share 87. They are FeCO claw and hook flexion vs extension, TiTa chordotonal flexion vs extension, the five campaniform fields of each leg, the bristle fields of each leg (plus the male sex comb), tarsomere 1 vs 2–5 for every tarsal GRN class (tarsomere not annotated), the coxal hair plates (BANC middle and hind legs: coxa/trochanter split not annotated), labellar l/i/s sensilla of one taste class (sensillum not annotated), the pharyngeal organs of one class (male CNS: all seven pharyngeal groups share one pool), the prosternal hair-plate axes, the seven haltere campaniform directions and abdominal flexion vs extension. The importer does not guess which neuron belongs to which sub-site: it deals the class by body id (D39) and lists each channel's neurons in `sensory_inputs.csv`. (b) Weak classes: BANC v888 annotates no campaniform neuron on the middle and hind legs, so those 20 channel groups take leg orphans with `cell_function=proprioception`. Many of their BANC types belong to other organs: SNpp50/51 (FeCO), SNpp45/52 (hair plate), SNta21/29/32 (tactile). The male CNS campaniform groups are mostly SNppxx (untyped), and BANC `abdpp` takes SNpp23 and SNxx25/31/32. (c) Missing: Ir52c/d (female: absent; male: 'not identified') and the sex comb in BANC are skipped; the eye is excluded (D37). Classes that match no neuron, or none with a kept synapse: BANC `tbt_lm_ta`, `tbt_rm_ta` and `co_lf_tita_ext`, and the 19 male CNS groups of the selector entry above (`hp_rf_*`, `co_*f_tita_*`, `tbt_*`, `grn_*f_ta1_ir52cd`, `jo_rant_d`, `brs_term`, `orn_*palp_or42a`). Reported to M3 and the coordinator. A revised table only needs the two `bio` commands rerun. 2026-12-15: the networks now use M3's revised table (726ba7d1, D50). The weak classes of (b) now take typed neurons only: 2 campaniform neurons (SNpp53) per middle and hind leg, shared by the five fields of the leg, and the male abdominal bristles take the MANC types of BANC's abdomen bristles. Of (c), only BANC `tbt_lm_ta` and `tbt_rm_ta` and the male `co_lf_tita_*`, `co_rf_tita_*`, `tbt_lm_ta`, `tbt_rm_ta`, `grn_*f_ta1_ir52cd` and `jo_rant_d` still match no neuron.
- 2026-12-15 (M4 review): the runner rewrote the imported connectome. The species profile fills the fields a network file leaves out, and the first M4 networks left out the Dale strictness and the synaptic scaling, so they ran with the Drosophila defaults (Dale 0.82, scaling 0.025). The Dale pass reads a cell's polarity from its type name ("interneuron" means inhibitory, a mammalian-cortex rule; a `:transmitter` qualifier counts only GABA and glycine as inhibitory) and clamps every weight to the STDP bound of 1.0; row scaling pulls each cell's summed input towards 1.0. In 300 steps of BANC they flipped 208,539 excitatory recurrent synapses to inhibitory and 50,551 the other way, flipped every inhibitory sensory entry, and clamped all 112,204 entries above 1.0 (M4 results, D51).
- 2026-12-15 (M4 review): the runtime's plasticity bound is \|w\| ≤ 1 (`STDPParams`, set by the engine, not by the snapshot), and a synapse above it can be depressed but never potentiated back. With the connectome scale (0.05 per synapse) every edge of more than 20 synapses sits above the bound, so plasticity ratchets the strong synapses down (BANC: 84,767 → 6,569 recurrent entries above 1.0 in 900 steps). Dividing the weights by their maximum and multiplying the cell types' `synaptic_gain` back is not equivalent in this runner (BANC, 300 steps, plasticity off: hidden 331 vs 148 Hz, MN 2.97 vs 3.86 Hz), so it is no fix (D54).
- 2026-12-15 (M4 review): developmental pruning removes a hidden cell that has had no bouton for `neuron_removal_delay_ms`, and it counts boutons in the morphology only. These networks have no morphology (D40), so from the refinement stage (80 s; 30 ms in the compressed run) every cell reads as bouton-less and the runner deletes connectome cells one per pruning pass once the delay has passed (D55).
- 2026-12-15 (M4 review): the muscle of an MN is not always on its soma's side. In BANC 22 output MNs leave through the nerve of the other side: both DLM5, 8 neck MNs (CvN6, CvN7, CvN9, CvNA1, CvNA2), 11 abdominal EFFabg MNs and one MNx01. The male CNS names no side in its exit nerves and leaves the VNC MNs' root side empty (D52).
- 2026-12-15 (M4 review): BANC annotates two PSI cells (the peripherally synapsing interneuron of the giant-fibre pathway) as wing MNs. The PSI synapses onto the DLM motor neurons, not onto a muscle (D53).
- 2026-12-15 (M4 review): the pathway metrics counted sensory → MN synapses, which the network does not hold (D34). Counting only held edges leaves the link retentions unchanged at two decimals (PER 0.89 / 0.90 / — / 1.00; leg sugar 0.98 / 0.60; ORN → PN 0.85 BANC, 0.63 male CNS) and the shortest paths unchanged.
- 2026-12-15 (M4 review): a channel pools afferents, and excitatory and inhibitory afferents of one channel can cancel onto a target: 67 BANC and 15 male CNS sensory entries summed to zero or to rounding noise (about 1e-17). The runtime read the noise as no synapse while the report counted it; the importer now drops these entries.
- 2026-12-14 (M3): NeuroMechFly's eye-camera orientations (`vision.yaml`) are MuJoCo Euler angles under `eulerseq: XYZ` (`mujoco_globals.yaml`); in MuJoCo upper case means extrinsic rotations, R = Rz·Ry·Rx. The angles are rounded (1.57, 3.14), so the two cameras mirror each other only to about 2e-3 (D46).
- 2026-12-14 (M3): NeuroMechFly uses one ommatidium map for both eye images without flipping either, so the same index lies posterior on the left eye and anterior on the right. The channel labels keep NeuroMechFly's numbering (D46).
- 2026-12-14 (M3): Webots refuses `getId()` on a PROTO's internal nodes ("called for an internal PROTO node") and returns −1, so contact points, which carry the touched solid's id, could not be matched to the body parts found with `getFromProtoDef`. `getFromId(contact id)` returns the same node object, so parts are matched by node.
- 2026-12-14 (M3): In a world without lights a Shape without an appearance still renders white, so the probe's floor was visible and the eyes reported the legs moving across it (the legs are visible to the eyes, as in a fly). A dark world needs an explicit appearance on every shape.
- 2026-12-14 (M3): The abdomen hangs on its ventral stop at rest. With no torque it falls from neutral to the −1.05 rad stop within 0.4 s in the tethered body: its weight acts at 4.7 mm model behind the hinge (about 1.1e-5 N m model when level), and the passive spring (2.9e-6 N m/rad, Froude-scaled from flybody) gives only 3.1e-6 N m even at the stop. A fly holds its abdomen up with tonic muscle activity, and no abdominal MN is in the contract (owner decision in the M3 results).
- 2026-12-14 (M3): With the proboscis at rest, the head capsule meets a surface below the head before the labellum does; the lobes lie in the head's ventral groove. Taste at the labellum needs the proboscis extended, as it does in a fly (PER).
- 2026-12-15 (M3): In the male CNS v1.0 the front-leg hair plates enter through the ventral and dorsal prothoracic nerves (SNpp45 through VProN, SNpp52 through DProN), not the leg nerve, and the palp ORNs through the maxillary-labial nerve; BANC's front-leg hair plates also use the prothoracic nerves. Male CNS subclass names use spaces ("chordotonal organ", "taste bristle").
- 2026-12-15 (M3): BANC v888 annotates 2 campaniform neurons per middle and hind leg (SNpp53), against 49 on the front legs, and the male CNS v1.0 types 2 SNpp53 per leg. Most of BANC's front-leg campaniform neurons cross-reference to untyped MANC neurons (SNxxxx, SNppxx). Neither connectome has a middle-leg taste-bristle tactile neuron (SNch10).
- 2026-12-15 (M3): The male abdominal-bristle selector `SNxx*` with no nerve took every untyped SNxx neuron on any nerve, including leg (ProLN 86, MetaLN 64, MesoLN 46), wing-base (ADMN 26) and terminalia neurons; the M4 import showed it as the terminalia group finding no neuron (D50).
- 2026-12-15 (M3): Untracked Supervisor getters are expensive. `fly_senses_io.hpp` first read four solids' positions, orientations and velocities with `getPosition`, `getOrientation` and `getVelocity`, each a round trip to Webots, every 8 ms step. Pose tracking (`enablePoseTracking`, `getPose`) and velocities from pose differences cut the senses' cost by 1.2–1.4 ms per agent step, more than the sense models cost (0.8–0.9 ms). `fly_body_io.hpp`'s aerodynamics (M2) still read the thorax velocity and orientation untracked every step.

- 2026-12-15 (M7): The male body (D30) goes NaN within seconds when it lies passive on its abdomen and rostrum, and so does the female generated at the male's size; the female at her own size does not. A 4 ms time step, a ten times larger world CFM, softer or harder contacts and an inertia floor do not prevent it. The NaN appears in one step from rest, with no LCP error and finite contacts (M7 results).
- 2026-12-15 (M7): ODE's Dantzig solver can return NaN for every force, with no error message, from a well-posed LCP. Its factorization update, when a row leaves the active set, used unit constants and lost every digit once the diagonal of A reached about 1e11 (light bodies, small inertias). Its `s <= 0` guard does not catch a NaN step length (D60).
- 2026-12-15 (M7): The physics plugin's collision callback runs after the world step in Webots (`dWorldStepAndSpaceCollide` steps first, then collides), so the contacts a step uses are the ones collected at the end of the step before.
- 2026-12-15 (M6): llvmpipe sizes its render thread pool from the host's cores, capped at 32, not from the container's CFS quota. In a `--cpus=2` worker on a 46- or 32-core host the eye cameras ran 32 threads: 67 % of CPU periods throttled on qc03, and 17–30 s of system time per 45 s run. `LP_NUM_THREADS=2` removes both; `LP_NUM_THREADS=1` is slower than the default.
- 2026-12-15 (M6): qc03 has no user lingering (sm01 has). A rootless container started from an ssh session there dies about 10 s after the session ends, when the systemd user manager stops. The cost runs survived only because other ssh sessions overlapped them. The deployed workers are not affected: the dphys role enables lingering for its service user (swarmhpc `webots_distributed_physics` tasks/host.yml).
- 2026-12-15 (M6): The eye cameras' render cost depends on what they see. A standing fly whose head is pitched at the floor costs most, a fly on its back or side least. Flat-floor eye costs are a lower bound for the orchard.

## Decision Log

- **D1 (2026-12-14, owner):** "the closest to biomimicry". Outputs are real MNs driving real muscles. DNs act through the VNC. Inputs are real sensory neurons.
- **D2 (2026-12-14, owner: approved):** a cycle-averaged wing beat at the 8 ms step. A stepped 200 Hz beat needs a cadence change the owner has not approved.
- **D3 (2026-12-14, decided in M1):** geometric scale S = 8, real (L³) density, Froude-scaled torques, stiffness and damping. Of the stable options it is the closest to the real fly: the smallest scale, the real density, and the shortest time stretch (√8 ≈ 2.8×). It was stable in position hold, torque mode and with no controller, with 6 contacts, tilt ≤ 0.05° (hold) or 0.94° (PD) and no drift; S = 8 with L² was not (NaN in hold). Cost: 10.7–12.5 ms per step in torque mode and 25 ms in hold, on the laptop. Larger scales were not cheaper by more than run-to-run noise.
- **D4 (2026-12-14, owner: option c):** the second fly uses the male CNS connectome v1.0 (released 2026-06-08 by Janelia FlyEM and collaborators, CC BY 4.0; Berg S, Beckett IR, Costa M, … Rubin GM, Jefferis GSXE, "Sexual dimorphism in the complete Drosophila male central nervous system connectome", Cell 189(18):5504–5526, 2026, doi:10.1016/j.cell.2026.08.015).
  - Coverage: the whole CNS (brain, optic lobes, VNC and the intact neck connective), 166,691 neurons. The bulk Feather tables come from a public GCS bucket without a login; neuPrint needs a login and is not used.
  - Contents: wing MNs (power DLMn a–f, DVMn 1–3; steering b1–b3, i1, i2, iii1, iii3, hg1–hg4; tension ps1, ps2, tp1, tp2), haltere and neck MNs, leg MNs named by muscle, and sensory classes (chordotonal, campaniform, hair plate, haltere, Johnston's organ JO-A to E).
  - Caveats are under Risks. The second fly's body is male (M1c).
  - Slot naming: the female fly (`AARNN_SLOT_06`) is BANC v888; the male fly (`AARNN_SLOT_09`) is the male CNS v1.0.
- **D5 (2026-12-14, M1):** no `BallJoint`. ThC and neck are Hinge2 (yaw, pitch) → a link solid (half the coxa mass for legs, 2 % of the head mass for the neck) → Hinge (roll). The yaw–pitch–roll order matches flygym's intrinsic joint order. The Hinge2 part is superseded by D18 (two hinges through a link); the order and the links are kept.
- **D6 (2026-12-14, M1):** wings are a kinematic chain of three physics-less hinges with the wing mass lumped into the thorax. They cost no ODE rows and are held folded at rest. Wing forces come later as cycle-averaged forces at the wing bases (D2).
- **D7 (2026-12-14, M1):** stance. The robot frame is the plane through the front and hind tarsal tips (thorax 5.43° nose-down in it), and the middle legs' FTi neutral changes from 103.00° to 99.32° so that all six tips touch (residual 3.5e-7 mm). This is the smallest change found to the NeuroMechFly neutral pose.
- **D8 (2026-12-14, M1):** inertia regularisation. Each solid's principal moments are bounded at ≥ 1/12 of the largest (and the triangle inequality is kept). This changes only rotational inertia about the long axis of thin leg segments. It removes the Webots edge-case warnings and does not change masses or centres of mass.
- **D9 (2026-12-14, M1):** joint ranges. Front legs use the musculoskeletal model (Özdil 2026), widened only where the neutral angle fell outside. Middle and hind ThC and all TiTa use flybody's range widths centred on the neutral pose. Middle and hind CTr and FTi reuse the front-leg ranges until T2/T3 musculoskeletal data are used. The passive tarsal joint uses flybody's ±0.36 rad. Neck and abdomen use flybody's ranges with the axis signs mapped. Passive stiffness and damping are flybody's values, Froude-scaled. The brief named Hooper et al. 2009 as the source; flybody's values were used as the nearest packaged per-joint set, and checking them against Hooper's measurements is open.
- **D10 (2026-12-14, M1b):** visual-only remeshing. The head, thorax, abdomen segments and proboscis are shown as remeshed copies of the NeuroMechFly meshes: inside/outside from the winding number along axis-aligned rays (fins cancel), surface nets on a grid sized for a target face count (5000 for the head and thorax, 2000 per abdomen segment, 2500 for the proboscis), with exact ray crossings as vertices, then Taubin smoothing. Masses, inertia, capsules and bounding objects are still computed from the source meshes, so the physics is unchanged.
- **D11 (2026-12-14, M1b):** the proboscis visual is posed retracted (folded under the head) and fixed to the head; the head collider is unchanged and still excludes it. Proboscis extension needs its own joint and motor neuron, which is later work.
- **D12 (2026-12-14, M1b):** wings are a flat, two-sided membrane (64 × 14 grid) on the convex hull of the NeuroMechFly wing outline, with the venation, tint and fringe in a texture whose UVs match the hull. Membrane alpha 0.30 and roughness 0.08 for a glassy sheen. The venation is procedural (costa, L1–L6, humeral, anterior and posterior crossveins), not traced from a specimen.
- **D13 (2026-12-14, M1b):** wing fold rest pose. A grid search over stroke, deviation and pitch corrections to the NeuroMechFly rest lays each wing on a height map of the thorax and abdomen with ≥ 0.01 mm clearance over the distal 55 % of the span and the medial margin 0.30 mm past the midline. The right wing is fitted first and added to the height map; the left wing lies over it. Rest angles (rad, stroke / deviation / pitch): right −1.508 / −0.100 / −0.154, left −1.483 / 0.075 / 0.146 (NeuroMechFly −1.833 / −0.250 / −0.104). The stroke lower limits follow the rest (rest − 0.05 rad). The wings are kinematic (D6), so this changes no ODE rows and no mass.
- **D14 (2026-12-14, M1b):** palette. Hues move from `visuals.yaml` toward a resting female *D. melanogaster*: head (0.68, 0.53, 0.31), thorax (0.64, 0.50, 0.31), legs (0.80–0.84, 0.67–0.72, 0.45–0.51), abdomen tan (0.78, 0.61, 0.36) with bands (0.10, 0.07, 0.045). The eyes and the arista keep the `visuals.yaml` colours.
- **D15 (2026-12-14, owner: approved):** no controller tone. Resting tone comes only from tonic (slow) MN firing in the network; a silent network leaves every joint passive. Probes before M4 use a tethered preparation.
- **D16 (2026-12-14, M2):** the DNp31 power-gate interim is dropped. DNs drive no muscle (D1); flight power comes only from the DLM and DVM MNs, which M4 imports. Until then the flight motor is silent.
- **D17 (2026-12-14, M2):** joint zero is the neutral pose. Webots joint springs pull toward position 0, so the PROTO leaves `position` at 0 with the endPoints posed at neutral, writes stops and motor limits relative to neutral, and gives each second hinge axis at the neutral pose. A Webots joint position is the anatomical angle minus `neutral_rad` (`body_spec.json` `joint_zero`); the controller converts both ways (`joint_zero()`), so muscles, sensors and wing poses work in anatomical angles. Until M3 the network's device channels still carry the raw Webots joint positions, which are now relative to neutral.
- **D18 (2026-12-14, M2):** no Hinge2Joint for physical joints. Each 2-DOF joint is two HingeJoints through a light link that carries half of the child's inertial, so total mass and inertia are unchanged at neutral (the ThC link already split the coxa 50/50). Cost about 1.6× (M2 results). Owner options: accept the cost; fix the axis-2 stop sign in the Webots fork and return to Hinge2 (restores the M1 cost); or Hinge2 without axis-2 stops (cheap, but 13 DOFs then have no hard range).
  - **Revised 2026-12-14 (owner: fix the fork and open the upstream PR):** fixed in Webots' ODE (Surprises), with a new test world: cyberbotics/webots#7191 and neuralmimicry/webots#5. `--physical-hinge2` returns the 13 two-axis joints to `Hinge2Joint`, with stops on both axes, at 0.6× the hinge-pair cost and the same mechanics (M2 results). The hinge pairs stay the default only until the fly's Webots has the fix (`nm-r2027a-acoustics-2` or later). Then the flag becomes the default.
- **D19 (2026-12-14, M2):** middle and hind legs reuse the front-leg muscle geometry, with angles taken relative to each leg's own neutral pose and mirrored for the right side. The musculoskeletal model has front-leg muscles only; T2/T3 geometry is an estimate until such data exist.
- **D20 (2026-12-14, M2):** force share per MN. SETi 0.1 and FETi 0.9 of the tibia extensor (single-spike forces below 0.1 µN for slow and about 10 µN for fast units, Azevedo et al. 2020; the tetanic split is an estimate). Other MNs take 1/n of their muscle, n from FANC Suppl. Table 1 where known, else 2.
- **D21 (2026-12-14, M2):** the muscles apply active force only. Passive stiffness and damping are the PROTO joint springs and dampers (D9), so the musculoskeletal model's passive force is not added again.
- **D22 (2026-12-14, M2):** spikes to excitation. Each output spike adds 1 to a leaky trace (τ 600 ms model time, capped at 3); excitation is the trace over the cap. Rate coding with a time constant close to the slow units' rise; revisit with the network's real firing rates in M4.
- **D23 (2026-12-14, M2):** single-MN probes use a tethered variant (`--tethered`): a static Robot holds the thorax through a hinge locked by ±1e-4 rad stops, so the thorax keeps its physics and its joints behave as in the free body; legs, head and abdomen stay dynamic. Probe-only; never in the fleet.
- **D24 (2026-12-14, M2):** flight model. Free-hover kinematics of Fry et al. 2005; mid-stroke angle of attack 45° (assumed; lift varies by < 5 % over 40–50°); stroke plane 45° to the robot frame; mean stroke trimmed to 2.0° for zero pitch moment; hover power excitation 0.25. Quasi-steady blade element over 32 phases and 16 strips with the Sane & Dickinson 2002 coefficients and C_rot 1.55; f·Φ ∝ P^(1/3) at the power set by the DLM/DVM rate (Gordon & Dickinson 2006); tension MNs trade frequency against amplitude. The cycle-averaged force is applied at each hinge with its moment, in the robot frame.
- **D25 (2026-12-14, coordinator):** the aerodynamic force is on by default for DrosophilaMelanogaster; `NM_FLY_AERO=0`, `off` or `false` turns it off for tethered limb probes. Legacy flies keep their own path and never get it.
- **D26 (2026-12-14, M1c):** jointed proboscis with flybody's joint set on the NeuroMechFly meshes: head → rostrum (Hinge, `rostrum_pitch`) → haustellum (hinge pair, `haustellum_yaw` on flybody's abduction axis, then `haustellum_pitch`) → labellar base (Hinge, `labellum_pitch`) → two lobes (Hinges on each lobe's dorsal line, `labellum_l_open`/`labellum_r_open`, mirrored). The neutral pose is the M1b retracted visual pose: the rostrum anchor 0.20 mm up into the head, the rostrum at −0.15 rad and the haustellum at −0.55 rad. Ranges are flybody's, sign-mapped and widened only to hold the neutral; passive stiffness and damping are flybody's, Froude-scaled. Colliders on the rostrum, the haustellum and each lobe (capsules); the labellar base has none. The proboscis mass leaves the head for its own solids, so total mass and stance are unchanged. Cost: 6 motors and 36 ODE rows in torque mode (M1c results).
- **D27 (2026-12-14, M1c):** proboscis muscles. There is no musculoskeletal model of the proboscis, so each MN class drives joint torques directly. One side's full drive per DOF is 0.55 × stiffness × the largest excursion from neutral: a bilateral pair at full activation (1.1 ×) holds the far end of the range against the spring. A class's MNs share it (1/n, n = MNs per side in BANC v888), with gains per class from McKellar et al. 2020's single-MN joint actions (where Schwarz et al. 2017 differs, McKellar is followed and the conflict flag kept); intermediate activation kinetics (12.3 / 49 ms, × √8); torques clamped to maxTorque. Pharyngeal, cibarial, salivary and MN8 classes move no joint; their activations are exposed for the M3b body model. The labellum pitch range (−0.35 … +0.70 rad) is an estimate: no published haustellum–labellum angle was found. The motors are rated 1e-8 N m (real), flybody's head value; flybody's own labrum actuator (1e-9 N m) cannot open a lobe past 0.33 rad against its spring. McKellar's absolute angles use their own convention (for example the haustellum at about 165–170° when feeding); only their changes from rest (rostrum +75–81°, haustellum +92–100°) are used, and they fit inside flybody's ranges (80°, 123°).
- **D28 (2026-12-14, M1c):** haustellum geometry and mass. The NeuroMechFly haustellum mesh is a midline fin with no volume, so the shaft is a procedural ellipsoid (half-widths 0.085 × 0.07 mm, an estimate) joining the labellar bulb. The haustellum mass is split by volume (shaft 1.57e-6 g, labellum 6.52e-6 g); the labellar base carries 20 % of the labellum mass and each lobe 40 %. The lobes are the bulb mesh cut at the midline (a clipped remesh), each closed.
- **D29 (2026-12-14, M1c):** gustatory sensillum sites, from the taste record's `gustatory_sensilla.csv`, as named positions only (GRN models come in M3). Labellum: L-, I- and S-type bristles and the taste pegs per lobe, placed by rule (L on the outer rim, I and S on the lateral face, pegs on the oral face) and snapped to the lobe mesh. Pharynx: the LSO on the haustellum, the VCSO and DCSO on the rostrum, per side. Legs: tarsomere 1 on the basitarsus and tarsomeres 2–5 on the fused distal tarsus, with Ling et al. 2014 counts (female fore 7/4/4/5/8, mid 6/4/1/4/6, hind 6/4/2/4/6; male fore 11/4/6/9/8, the male tarsomere 2 count unverified and kept at the female's 4), and the tibia's presumptive taste sensilla (11 per leg, low confidence). Wings: the anterior margin as a segment from 0.15 to 0.95 of the span, 40 sensilla per wing (count definitions disagree: per wing or per face). Female ovipositor: 10, low confidence.
- **D30 (2026-12-14, M1c):** male body for the second fly (D4). Length ratio 0.88: the mean of the thorax-length ratio 0.87 (David et al. 2003) and the wing-size ratio 0.890 (Houle et al. 2017); its cube (0.681) matches the wet-mass ratio 0.67 (Liao et al. 2020). The male is a Froude-similar copy of the female: lengths × 0.88, masses × 0.88³, inertia × 0.88⁵, stiffness and torques × 0.88⁴, damping × 0.88^4.5, speeds × 0.88^−0.5; it shares the meshes (scaled in the PROTO). Male features: tergites A5 and A6 solid dark (0.085, 0.06, 0.04); the terminal segment shortened to 0.72 and rounded (no A7; estimate, Foronda et al. 2012); procedural terminalia (epandrium, cerci with bristles, surstyli; sizes estimated; Rice et al. 2019); a sex comb of 11 blunt dark teeth, 0.025 mm long (estimate), along the distal half of the foreleg basitarsus on its prolateral-ventral face (10–12 teeth, range 7–14; Kopp 2011; Cloud-Richardson et al. 2016); the male venation and tarsal counts. Until M4 the controller tables are the female's and the controller selects the new body by the female PROTO name only.
- **D31 (2026-12-14, M1c):** visual gaps of M1b. Venation: the Houle et al. 2017 landmark means (Dryad, CC0) fitted onto the NeuroMechFly outline by a similarity transform that puts the five vein tips on the margin; the veins are smooth curves through the landmarks; L6 and the fringe stay procedural. Ocelli: three lenses of radius 0.02 mm on a dark ocellar triangle draped on the vertex (lens positions and the 0.035 mm margin are estimates). Antennae: the funiculus is the remeshed NeuroMechFly scan instead of a fitted ellipsoid. The wing base is unchanged (M1c results).
- **D32 (2026-12-14, M1c):** labellum contact sensors are bumper TouchSensors: each lobe reads 1 while its collider touches another solid, else 0. Webots measures the "force" and "force-3d" types only on the fixed joint between a TouchSensor and its parent solid, so a TouchSensor that is a joint endPoint (a lobe) never reports a force. A graded force would need a separate sensor body fixed to each lobe (6 more ODE rows each, and its own weight to subtract); M3 adds it only if the labellar mechanosensory neurons need force.
- **D33 (2026-12-14, coordinator under the owner's rule to take the option closest to biomimicry):** the rostrum and haustellum retraction stops move 0.10 rad below flybody's (rostrum −0.15, haustellum −0.25 rad from rest), so the range holds McKellar et al. 2020's MN2V retraction of 5° (0.087 rad) from rest. The extension limits, the muscle drive (set by the extension excursion, D27) and the rest pose are unchanged. A single rostrum retractor or MN3 still reaches the new stop; MN1's haustellum flexion settles at its spring balance (M1c results).
- **D34 (2026-12-14, M4):** network layout. One hidden layer (the designed-circuit layout of `scripts/aarnn_circuit.py`), so every connectome edge between two selected central cells has a slot in `w_hh_rec[0]`. A layered layout keeps only edges between adjacent layers, and the connectome is not layered. Sensory channels feed `w_in`, MNs are the output layer (`w_out`). The runner has no slot for sensory → MN synapses, for synapses onto afferents (presynaptic inhibition) or for MN central outputs; the import counts each in the report (Surprises).
- **D35 (2026-12-14, M4):** size and selection. Under the rule "closest to biomimicry that the fleet can execute": 12,000 hidden cells, the dense runner's limit with growth on in an 8 GB worker (the current fly worker holds 7.8 GB). Measured: about 34 bytes per hidden² entry, plus a copy of the recurrent matrix and its counters at every birth, about 1.3–1.6 ns per hidden² entry per step (M4 results). DN + AN + the whole VNC (16,000) is killed at 8 GB; the whole CNS needs the sparse backend, which today runs only in the explorer with a non-AARNN neuron (open decision D-SW-003), so it is not proposed for M7. Selection: every DN (the brain's whole motor output; the check needs them), the named PER cells, then three coupling tiers: 6,000 premotor cells (the most synapses onto the output MNs; VNC, ascending and SEZ cells), 2,000 VNC and ascending cells coupled to the selection (afferent and DN targets), 2,669 central-brain cells coupled to it (DN inputs, antennal-lobe, AMMC and SEZ relays). A sweep of the split at 12,000 (BANC, MN premotor median): VNC-only fill 0.80 but proboscis 0.12 and no PN; VNC 9,000 + brain 1,669 0.76; premotor-first 3,000/6,000/1,669 0.79, 5,000/4,000/1,669 0.83, 7,000/2,000/1,669 0.86, 6,000/2,000/2,669 0.85 with the best PER, PN and proboscis retention: chosen. The whole VNC core (16,000) gave 0.86. With PR #124 (measured on the laptop, not merged) the closest feasible selection grows to every DN, AN and VNC cell plus about 2,400–2,700 brain cells (premotor-first): it fits 8 GB (6.1 GB peak) and retains more of every effector's premotor input, but steps in about 550 ms on the laptop against 262 ms (both before D51), so it also needs the M6 step-time measurement on a soak host and an inference interval to match. Recommendation: ship 12,000 now; regenerate at the VNC-complete size after #124 merges and M6 confirms the step time. Sources: M4 results; `runner_step_bench`.
- **D36 (2026-12-14, M4):** output MNs are those of effectors the body has: legs, wings, neck, proboscis and pharynx (the pump), abdomen. Haltere (BANC 27, male 16), antenna, eye, crop, uterus, salivary and thoracic-abdominal MNs have no joint in the body and are listed in the report. Every MN keeps its muscle, action, body DOFs and model units in `mn_outputs.csv` (contract `drosophila_mn_muscles_v1`). Unresolved: abdominal MNs (dorsal vs ventral muscle not annotated) and neck MNs (per-muscle head action, Strausfeld et al. 1987, still to be tabled) drive `abdomen_pitch` and the neck DOFs without a direction; 4 BANC wing MNs have no flight class. Owner decisions (report): a haltere joint for the haltere MNs, and the neck/abdomen direction tables.
- **D37 (2026-12-14, M4):** the eye channels (4,326 of the 4,828) are left out of both networks. Their targets are the lamina and medulla: 72,947 optic-lobe intrinsic and 7,316 visual projection cells in BANC, which do not fit the dense runner (D35). An eye channel without its targets would drive nothing. Vision needs the sparse backend with AARNN dynamics (D-SW-003). The male CNS R1–R6 completion (D43) is ready for that import.
- **D38 (2026-12-14, M4):** signs. Acetylcholine +1; GABA, glutamate, glycine and histamine −1 (the explorer convention of the T1 extract). Dopamine, serotonin, octopamine and tyramine cells are typed `Neuromodulatory:<transmitter>`, so the runner's neuromodulation (`classify_modulatory_cell`) releases their modulator (the 25 November rule); their wired synapses are kept at +1, provisional, for the owner. Unknown +1. Transmitter: BANC verified, else predicted; male CNS ground truth, else the type consensus, else the prediction. Since 19 Dec 2026 a predicted monoamine is taken only at score ≥ 0.8 (`[transmitters] monoamine_min_score`; at that score BANC monoamine predictions are right 90-94 % of the time on verified cells, against 16-40 % over all scores). Below it the cell's transmitter is unknown, so it is neither `Neuromodulatory:<transmitter>` nor a volume-transmission source; it is kept and the report counts it (`transmitters`).
- **D39 (2026-12-14, M4):** sensory inputs follow the M3 contract. One sensory node per channel. Channel groups with the same selector share one pool of afferents; the pool's proofread neurons, sorted by body id, are dealt round-robin to its channels, so each afferent feeds exactly one channel and the node's outgoing synapses are the sum of its afferents'. A pool with fewer afferents than channels lets channels share an afferent, each with an equal share of its synapses (68 male CNS and 40 BANC channels with the table of 726ba7d1; 34 and none with 31144050). The contract's `NA` matches an unannotated field (the pharyngeal sugar and bitter GRNs). This deals afferents to range-fractionated channels without knowing each afferent's tuning (BANC does not annotate it): an assignment, not connectome, recorded per channel in `sensory_inputs.csv`.
- **D40 (2026-12-14, M4):** edges of at least 3 synapses. Edges of 1–2 synapses are mostly detection noise and carry 1.9 M of the synapses between selected BANC cells; the threshold 5 of the T1 extract lowers the BANC MN premotor median from 0.76 to 0.70 and loses 6 DN paths (same fill). Weight scale 0.05 per synapse (explorer calibration of the T1 extract), `RS` cells, no morphology for now (the point-only reconstruction stops at 50,000 connections; the dense loop costs the same).
- **D41 (2026-12-14, M4):** storage. The network files follow the repository convention (`network_*.json` is git-ignored). Committed: the importer, the configs, the reports with the files' SHA-256, the tables and the label files; the networks regenerate in under a minute. Where M7 stages them for the fleet is an owner call (report).
- **D42 (2026-12-14, M4):** male CNS brain MNs take the effector, muscle and BANC type of their BANC match (BANC `malecns_cell_type`, which points at male CNS v0.9 names); without a match a proboscis class name (MN1–MN13, MNx, CEM) gives the proboscis and a cervical-nerve name (CvN) the neck. Male leg MNs carry short body ids, so the controller cannot resolve them by the BANC root-id rule: the M7 controller resolves every output through `mn_outputs.csv` (simulation_environment follow-up).
- **D43 (2026-12-14, M4):** male CNS R1–R6 completion by lamina cartridge, documented as reconstruction, not connectome: six R1–R6 terminals per cartridge (one L1 per column); traced terminals go to the cartridge of their strongest L1/L2/L3 partner; each missing terminal gets the median synapses of the traced terminals onto each lamina type; untraced fragments in a cartridge are replaced, not added to. Result: 1,767 cartridges, 1,383 traced terminals assigned, 9,219 reconstructed; template L1 40, L2 42, L3 10, T1 1 synapses per terminal (`malecns_r1r6/`). The fragments carry no lamina synapse in the significant-only weights. To be wired with the optic lobe (D37); the M3 eye channels then map ommatidia onto cartridges (neural superposition), a further reconstruction step.
- M3's decisions start at D44: D34–D43 belong to M4 (aarnn_rust #146), written in parallel.
- **D44 (2026-12-14, M3):** the sensory contract `drosophila_senses_v1`. `docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv` is the authoritative label table (naming rule in that folder's README): 322 channel groups, 4828 channels (4824 in the female, 4828 in the male; 4326 of them photoreceptors). Each channel is one afferent class bound to its BANC v888 annotation (field, value, filter) and to the male CNS v1.0 class, types and entry nerve. The controller models the afferent, not a signal processor: physical stimulus → receptor response (tonic set point, phasic velocity, Hill dose–response with adaptation, Weber-adapting photoreceptor) → firing rate in real-fly Hz → a deterministic spike train (a phase accumulator seeded by an FNV hash of the label). The AARNN API spikes an input when its frame value is ≥ 0.5, so a channel sends 1 in a frame if it fired since the last frame (at most one spike per channel per frame; where frames fall is the caller's choice, D56). Magnitude is carried by range-fractionated members (`_0` = lowest threshold), as the receptor populations do (Mamiya et al. 2018 for the FeCO claw, hook and club). Rates, time constants and velocity thresholds are real-fly values; joint velocities reach them × √8 and linear velocities ÷ √8 (D3). The network's own sensory label list sets the order; a label without an organ stays silent and is reported. The contract is opt-in: a fleet binding selects it with `"sensory_encoder": "drosophila_senses_v1"`; `auto` still resolves to `devices` for the bio fly until the M4 networks carry these labels (M7).
- **D45 (2026-12-14, M3):** cuticle chemistry. Each body carries its own cuticular hydrocarbons for other flies' contact chemoreceptors, written into the PROTO's `description` field as a substance table: the female `nm_substances: chc_711hd=1` (7,11-heptacosadiene), the male `nm_substances: chc_7t=1` (7-tricosene), in units of one fly's own cuticle (Ferveur 2005; Toda et al. 2012; Thistle et al. 2012). The own cuticle is never tasted (no self-collision). The pheromone GRN classes follow Thistle et al. 2012 and Vijayan et al. 2014: ppk23⁺ ppk25⁻ (M cells) respond to 7-T, ppk23⁺ ppk25⁺ (F cells) and Ir52 cells to 7,11-HD; Ir52c/d on the male foreleg (Koh et al. 2014).
- **D46 (2026-12-14, M3):** compound eyes. Two Webots cameras sit at the NeuroMechFly v2 `vision.yaml` eye poses (MuJoCo `eulerseq` XYZ is extrinsic: R = Rz·Ry·Rx), horizontal field 2.687 rad, 225 × 256 pixels (the NeuroMechFly raw image halved; still finer than the acceptance angle everywhere), near plane 0.16 mm model. The 721 ommatidia of each eye use NeuroMechFly's `ommatidia_id_map` after its fisheye correction (k = 3.8, zoom 2.72); each ommatidium's optical axis is the mean raw-camera direction of its pixels, and its input is a Gaussian-weighted sum over the camera pixels around that axis with an acceptance angle of 4.5° FWHM (Gonzalez-Bellido et al. 2011). One axis list in the camera frame serves both eyes, as in NeuroMechFly, so ommatidium numbering is not mirrored (index 000 is posterior on the left eye and anterior on the right). The body parts NeuroMechFly hides from its eye cameras are hidden from these cameras (thorax, head, rostrum, haustellum, front coxae); the legs stay visible. Photoreceptors per ommatidium: R1–6 = 0.5 (G + B), R7 = B (the camera has no UV), R8 = B in pale and G in yellow ommatidia (216 pale, 505 yellow, NeuroMechFly), with Weber adaptation (τ 0.3 s real) and sRGB-to-linear input. The eyes render every 32 ms model (`NM_FLY_EYE_PERIOD_MS`) and can be switched off (`NM_FLY_EYES=0`) for cost tests.
- **D47 (2026-12-14, M3):** assumptions flagged for review, each the closest reading of the sources found, none verified in Drosophila: Johnston's organ zones C and E take antennal deflection toward and away from the head respectively, with zones A, B and D on the own wingbeat's vibration and airflow, and no sound field (Kamikouchi et al. 2009; Yorozu et al. 2009); hair-plate set points sit near the end of each joint's range (Pringle 1938; Dallmann et al. 2023); tarsal (TiTa) flexion is the negative direction (withdrawn in D56: + = flexion, from the PROTO geometry); the haltere rate channels respond to body rotation only while the wings beat, with thresholds of 100 and 800 deg/s real (Fayyazuddin & Dickinson 1996; Dickinson 1999); the leg chordotonal organs other than the FeCO, the mid- and hind-leg campaniform fields (2 typed neurons per leg, D50) and the "aversive" labellar class (bound to high salt) have the weakest sources (`confidence` column).
- **D48 (2026-12-14, M3):** the world's chemistry. A Solid or Robot whose `description` holds `nm_substances: <name>=<value> …` carries that chemistry to whatever touches it (mol/L for solutes, water = 1 for an aqueous surface); `nm_odours: …` makes it an odour source. A contact is matched to a surface by its ODE contact position, which both the fly's and the surface's contact lists carry (1 µm model tolerance). The GRN input is contact × the touched surface's table through each class's dose–response (Dahanukar et al. 2007; Jiao et al. 2008; Moon et al. 2006; Lee et al. 2009; Cameron et al. 2010; Chen et al. 2010; Zhang et al. 2013; Jaeger et al. 2018; McDowell et al. 2022; Masek & Keene 2013; Ahn et al. 2017; Fischler et al. 2007; Ganguly et al. 2017; Xiao et al. 2022); bitter compounds block the sugar cells (Meunier et al. 2003; French et al. 2015), and osmolarity inhibits the water cell (ppk28). Odour at each funiculus and maxillary palp is Q / r (r ≥ 1 mm real) until M3b brings airflow and plumes; humidity rises near wet surfaces by the distance to their centre (M3b refines both). Pharyngeal GRNs read the touched substance only while the pump MNs (MN11D/V, MN12D/V) are active, and labellar taste pegs only with the lobes open.
- **D49 (2026-12-14, M3):** load sensing. A joint's campaniform field reads the cuticular strain left after the joint's passive elements, m = τ_muscle − k·q − c·q̇ (Zill et al. 2004), normalised by the joint's maximum torque, with thresholds of 0.5 % and 3 % for the range-fractionated members; the dorsal and ventral trochanteral fields take opposite signs, the dorsal one reading the body's weight (Zill et al. 2012; Dinges et al. 2021). The tarsal campaniform fields read the passive TaTa deflection (|θ| / 0.36 rad; thresholds 2 % and 10 %). There is no separate force sensor: Webots measures force only on a TouchSensor fixed to its parent (D32), and a joint moment needs no extra ODE rows.
- **D50 (2026-12-15, M3, from the M4 import's reports):** typed selectors and documented absences. The M4 import (aarnn_rust #146) found channel groups that matched no neuron, or none with a kept synapse. The table is authoritative from commit 31144050, so the 52 changed rows are listed here:
  - male front-leg hair plates (`hp_lf_*`, `hp_rf_*`, 6 rows): `entryNerve=ProLN|VProN|DProN`. SNpp45 enters through VProN and SNpp52 through DProN, as BANC's front-leg hair plates use the ventral and dorsal prothoracic nerves (11 left, 8 right).
  - male palp ORNs (`orn_lpalp_or42a`, `orn_rpalp_or42a`): `entryNerve=MxLbN` (18 per side).
  - taste-bristle tactile neurons, front and hind (`tbt_lf_ta`, `tbt_rf_ta`, `tbt_lh_ta`, `tbt_rh_ta`): male type SNch10 on ProLN or MetaLN (front 11/9, hind 24/37), as BANC's front and hind classes are SNch10. Neither connectome has a middle-leg SNch10, so `tbt_lm_ta` and `tbt_rm_ta` are documented absent in both; middle-tarsus touch still reaches the network through `brs_lm_ta` and `brs_rm_ta`.
  - TiTa chordotonal organ, front legs (`co_lf_tita_flex/ext`, `co_rf_tita_flex/ext`): BANC adds the front-leg orphans of the chordotonal cell types SNpp43/SNpp44 to the unspecified front-leg CO class (left 3 → 5, right 13 → 21), a type-matched assignment, because one of the left pool's dealt afferents had no kept synapse. The male CNS has no front-leg TiTa type: BANC's front-leg CO neurons cross-reference to the male FeCO types (SNpp39/40/41/43/47) that the `feco_*` rows already take, so these four groups are documented absent in the male CNS.
  - leg campaniform sensilla (`cs_<leg>_{trd,trv,fe,ti,ta}`, 30 rows): typed selectors only. BANC's middle and hind legs use the campaniform classes, including the bilateral ones (2 neurons per leg), instead of the orphan-proprioceptor fallback, which had taken hair-plate, FeCO and bristle cell types (SNpp45/52, SNpp50/51, SNta21/29/32). The male CNS's middle and hind rows use SNpp53 only (2 per leg). The male front rows keep SNpp53|SNppxx, now documented: SNppxx (with SNxxxx) is the MANC cross-reference of BANC's front-leg campaniform neurons, an assignment by cross-reference. The five fields of a leg share these neurons, far fewer than the leg's sensilla.
  - male abdominal bristles (`brs_labd`, `brs_rabd`): were `SNxx*` on any nerve, which also took leg, wing-base and terminalia neurons; now the MANC cross-references of BANC's abdomen_bristle class (SNxx01/03/04/05/06/14/15/22) on AbN2–AbN4 (235 left, 241 right).
  - male terminalia bristles (`brs_term`): the MANC cross-references of BANC's terminalia bristles (SNxx04/07/08/10/12) on AbNT (64).
  - male right JO-D (`jo_rant_d`): documented absent; the male CNS types JO-D on the left only (JO-DA, JO-DP).
  - unchanged and still absent: Ir52c/d (`grn_lf_ta1_ir52cd`, `grn_rf_ta1_ir52cd`, male only; not identified).
  - Shared pools stay (M4's D39): 226 BANC groups share 89 pools, 230 male CNS groups share 85 (before: 226/89 and 234/87). The import deals a pool's neurons by body id, so each channel of a pool gets a disjoint subset of the real afferents. The research README documents the selector rules, the pools and which rows are assignments.
  - Result (M4 import on the laptop, 15 December): BANC 496 of 498 channels with afferents and 9300 of 9757 afferents with a kept synapse; male CNS 493 of 502 channels and 6394 of 6528 afferents. The M4 `bio` networks must be regenerated from this table.
- **D51 (2026-12-15, M4 review):** runner maintenance on imported networks. A connectome network must reach the runner as imported, with growth adding to it. Off, each because it rewrites the connectome (measured, M4 results): the Dale pass (`aarnn_dale_strictness` 0; the connectome fixes each synapse's sign by its presynaptic transmitter, D38, so Dale's law holds by construction) and synaptic scaling (`aarnn_synaptic_scaling_strength` 0), plasticity (D54) and bouton-based neuron removal (D55); off since the first import: import rewiring (the profile keeps 78 % of the edges and rescales them by distance and region), gap junctions (none in the tables) and the migration of morphological contacts. The transmitter stays out of the type names. On, from the Drosophila profile, because none changes an imported synapse (sign check, also over a compressed developmental schedule): growth (newborn cells with their own synapses; the owner's rule), neuromodulation (`Neuromodulatory:<transmitter>` cells release their modulator, D38, and volume transmission, radius 0.28, strength 0.09), the developmental stage schedule (growth, I/O formation and morphology intervals by stage; the I/O counts are above their targets, so it forms no I/O node), sleep (900 ms in every 120 s), the theta rhythm, the perceptual loop and world model, the metabolic update, the NMDA gate and the slow maintenance pass itself (every 5 ms; with Dale and scaling off it leaves the weights alone). `NM_REALTIME_DISABLE_WEIGHT_MAINTENANCE` plays no part: the checks ran with it removed from the environment.
- **D52 (2026-12-15, M4 review):** the side in an MN's label and decoder row is its muscle's. BANC: the side of the exit nerve (`nerve` `left_…`/`right_…`), 616 MNs; the 111 abdominal MNs of the abdominal nerve trunk, which names no side, are unresolved. Male CNS: no nerve side, so the side comes from BANC: per MANC type (BANC `manc_type`) and per male CNS type (BANC `malecns_cell_type`), the BANC MNs whose exit nerve is on the soma's side or on the other side; if all agree, the male MN takes its soma side or the other side; if they disagree, or no BANC MN of the type has a sided nerve, the side is unresolved (no guess). Result: 560 on the soma side, 22 on the other side (MNad06 8, MNad54 4, CvN6 2, GNG641 2, DLMn a, b 2, ADNM2 MN 2, MNad46 2), 182 unresolved (abdomen 138, proboscis 15, leg 10, neck 10, wing 9). Disagreeing types: DLMn c-f (8 male MNs; one of nine BANC MNs typed DLMn c-f leaves on the other side), MNad01, MNad02, MNad11, ADNM1, CvN7, MNad42, MNad43, MNx01; types with no sided BANC nerve: those of AbNT, AbN2–4, DProN, MetaLN, PhN, MxLbN, MesoLN, ProLN, MesoAN. Labels are `MN:<type>[:<class>]:<L|R|U>:<body id>`; an unresolved leg or wing MN stays in the network and drives no joint, the neck, proboscis and abdominal MNs keep their (midline or still unresolved, D36) DOFs. Owner decision: the 8 male DLMn c-f MNs (a single BANC body decides them).
- **D53 (2026-12-15, M4 review):** the PSI (peripherally synapsing interneuron; King & Wyman 1980, J Neurocytol 9:753; Tanouye & Wyman 1980, J Neurophysiol 44:405) is a hidden cell, not an output: it relays the giant fibre to the DLM motor neurons and has no muscle. Like any hidden cell it keeps its synapses onto MNs (`w_out`). The pleurosternal steering muscle ps1 keeps its own MNs: BANC PSn_u (MANC type `ps1 MN`, target pleurosternal muscle) and PS1 (MANC type MNwm36, target ps1 muscle), and the male MNwm36 through BANC. BANC: 2 PSI move from the outputs to the hidden layer (727 MNs, 12,006 hidden cells); the male CNS has no PSI among its MNs.
- **D54 (2026-12-15, M4 review):** long-term plasticity is off on the imported networks (`plasticity_enabled = false` in the configs, `aarnn_plasticity_enabled` in the file), because the runtime bound \|w\| ≤ 1 and the above-bound ratchet flatten every edge of more than 20 synapses (Surprises). Growth stays on, so the networks still change by experience through newborn cells and their synapses. The fix is in the runtime, not the connectome: a per-network STDP bound (or a plasticity rule relative to each synapse's imported weight). Owner decision: re-enable plasticity once the runtime takes the bound from the network.
- **D55 (2026-12-15, M4 review):** bouton-based neuron removal is off (`development_pruning_interval_ms` 1e12, as in `scripts/aarnn_circuit.py`), because it counts morphological boutons only and these networks have none (D40): it would delete connectome cells with thousands of synapses. The developmental stage schedule otherwise stays on (D51). The runtime fix is to count the weight-matrix synapses as boutons when a network has no morphology; then pruning of newborns that never connect can return.
- **D56 (2026-12-15, M3, from an independent review of simulation_environment #22 and aarnn_rust #148):** sensing corrections. No label, count or order changed, and `sensory_channels.csv` is unchanged.
  - Johnston's organ mirror: the right antenna's push direction (a force) is the left's mirrored as a polar vector, (x, −y, z). The first version mirrored it as an axial vector, which swapped the right organ's zones C and E. A mirror-symmetric stimulus (still air, air from the front, a pitched head, the own wingbeat) now drives the two organs alike, and a head roll drives them oppositely. Which of C and E reads deflection toward the head stays a D47 assumption.
  - TiTa sign: + = flexion, as at the FTi. In the PROTO both hinges have the axis (0 1 0) on a segment that runs along −z, and the musculoskeletal moment arms make + FTi flexion. D47's TiTa assumption is withdrawn.
  - Per-sex bodies. The generator writes each sex's joint stiffness, damping and torque scale, mass, length ratio and abdomen collider into `kSenseBodies` (from `body_spec.json`, `body_spec_male.json` and both PROTOs); the senses take the sex from the PROTO type. In the male:
    - the campaniform fields read his own joints (about 0.6× the female's springs and torque scale);
    - wing load is normalised by his weight (0.69 against 1.00 mg);
    - the antenna and palp positions and the eye–head boundary scale by his length ratio (0.88).
    `bio_body_selected` accepts `DrosophilaMelanogasterMale`.
  - Terminalia: the last 15 % of each sex's abdomen collider, in the abdomen frame. This is an estimate: the female's ovipositor taste site lies about 10 % of the length from the tip. It replaces a fixed 1.0 mm from the abdomen origin.
  - Ingestion: the pharynx tastes only the fluid of a lobe that is drinking (open on a wet surface); when both lobes drink, their fluids mix equally. The first version could taste the other lobe's dry cuticle or a closed lobe's surface.
  - Club neurons: the high-passed TaTa velocity (substrate vibration reaching the leg through the tarsus) joins the high-passed FTi velocity, and the larger of the two drives the cell, as the CSV's `response` says.
  - Tegula hair plate: reads the wing out of its folded rest from the wing's pose (the largest of stroke, deviation and pitch off the neutral fold; threshold 0.1 rad). It had read the flight motor's power flag.
  - Start-up: every adaptation state starts at its steady state (the first update relaxes it fully), and each eye's photoreceptors adapt to the first image that eye sees, so no channel bursts at start. A contact present from the first step counts as an old, adapted contact.
  - Inputs:
    - `nm_substances` and `nm_odours` ignore case and tolerate whitespace, including around `=`; unknown names and malformed entries are logged once per surface;
    - a taste class the model does not know stays unmapped and is reported (it had been bound silently to Ir52c/d or Ir76b);
    - a gap or duplicate in an io_alignment file's sensory `channel_index` is an error, because it would shift every later label;
    - the world's substance and odour sources are rescanned when the number of top-level nodes changes (checked once per model second). A source added deeper in the scene tree, or a description edited in place, needs `rescan()`.
  - Frames. `update()` runs every basic step on simulated time, so the spike trains are a function of the simulation alone. A frame carries at most one spike per channel, and where frames fall is the caller's choice:
    - the senses probe takes one every 32 ms of simulated time, so its frames repeat exactly from run to run;
    - the fleet controller sends one whenever its wall-clock `inference_interval_ms` has passed. There a frame spans a varying amount of simulated time, and frame contents do not repeat from run to run.
    Fleet timing is unchanged here.
- **D57 (2026-12-15, M7):** Hinge2 joints by default. The engine the flies need is the fork `nm-r2027a-acoustics-3` (simulation_environment #21), which carries the axis-2 stop fix (D18, cyberbotics/webots#7191). It is pinned in swarmhpc `webots_engines.yml` but not yet selected: the live single world still runs `r2025a_deb` until the R2027a cutover, and these R2027a-format bodies run only after it. `nm_r2027a_acoustics_1` lacks the fix and stays selectable, and nothing checks the engine at load, so an engine without #7191 would ignore the axis-2 stops and let the legs over-rotate; selecting the engine for the flies is part of their release. The generator now writes every physical two-DOF joint as a `Hinge2Joint` unless `--hinge-pairs` asks for the D18 hinge pairs (`--physical-hinge2` is still accepted). The joint kinds change, and with them the hinge pairs' 14 light link solids go, so each body's total mass now equals its spec mass exactly (−0.32 % female, −0.9 % male against the hinge-pair bodies); the 14 Hinge2 anchors are the only other field change (independent review, field-by-field PROTO comparison). 334 ODE rows under position hold and 282 in torque mode (418 and 366 with the hinge pairs); every motor and sensor name, axis, stop, spring, damper and rating, and so `kDofs`, the labels and the decoder, are unchanged (generator test `hinge2_and_hinge_pairs_expose_the_same_devices`). Both PROTOs and body specs are regenerated in aarnn_rust and mirrored byte for byte in simulation_environment. The CI world-load check runs upstream R2027a for one step; the stop bug acts only on a joint pushed past an axis-2 stop, so the worlds still load. A rollback to the hinge pairs is a regeneration with `--hinge-pairs`.
- **D58 (2026-12-15, M7):** the MN decoder `drosophila_mn_muscles_v1` for the M4 networks, its population code and the per-sex muscle layer.
  - Every output label `MN:<type>[:<class>]:<L|R|U>:<id>` is looked up in its network's `mn_outputs.csv` (simulation_environment `fly_data/mn_outputs_{banc,malecns}.csv`, byte copies, compiled into `kMnOutputs`; labels are unique across both networks, so one decoder serves both sexes). The row, not the label text, gives the side, muscle, DOFs, model units and class (D42: male ids are short, leg MNs carry no class token).
  - Leg MNs: the leg comes from the row's DOFs and must agree with the side. Musculoskeletal units drive the Hill-type muscles of `kMuscles` on that leg (FETi fast, SETi slow, others intermediate kinetics). Leg muscles without a unit drive their joint directly through `kLegDirectMuscles`: the long tendon muscle and the tarsus depressor flex the TiTa (+), the tarsus levator extends it (−) (Soler et al. 2004; Azevedo et al. 2024). Their full drive per side follows the D27 rule (2 × 0.55 × the joint's stiffness × its excursion to the stop in that direction), with each sex's own stiffness.
  - Wing MNs take their flight-muscle class from the row's class, proboscis MNs their proboscis class. A row whose annotated muscle names another class keeps the class (the cell type) and is flagged `TARGET_CLASS_CONFLICT` (the male MN2D annotated on m4b).
  - Inert, logged once per reason with the first labels: an unresolved side (U, D52); neck and abdominal MNs (no direction table yet); the femur reductor (its direction on this body is not measured); leg rows without DOFs; wing rows without a known class; MN labels in no table. BANC: leg 357 (78 direct), wing 60, proboscis 57, inert 253 (unresolved side 111, neck 49, abdomen 57, femur reductor 34, wing class unknown 2). Male CNS: leg 347 (73 direct), wing 52, proboscis 44, inert 321 (unresolved side 182, neck 33, abdomen 76, femur reductor 20, leg without DOFs 10).
  - Population code. All MNs of one muscle unit on one leg share that unit's peak force: share = w / Σw over the pool, with w = 9 for a FETi and 1 otherwise (FETi 0.9 : SETi 0.1 in BANC, from Azevedo et al. 2020's single-spike forces, an estimate; the male CNS types both as "Ti extensor MN", so they share equally). Force rises with recruitment and rate and never exceeds the muscle's own peak force (Hill model, then the joint's torque rating). A direct leg muscle's drive is divided among its pool; a proboscis class's side drive among that class's MNs on that side in the network. Flight power is the mean drive of the power MNs (M2).
  - Rate to activation: unchanged from M2. The API reports at most one spike per output per frame, so an MN's rate reaches the decoder as the share of frames in which it spiked. `FlySpikeDrive` turns that into excitation (leaky trace, τ 600 ms, 3 spikes = full; at the 250 ms interval a spike in every frame gives 0.98), and each muscle's activation follows its real kinetics × √8 (D3). Real MN rates of tens to hundreds of Hz are compressed into that frame share; a multi-spike output path is a runner change.
  - Per-sex muscle layer. `scripts/gen_fly_body_tables.py` writes `kMotorBodies` from `body_spec.json`, `body_spec_male.json` and both PROTOs, with no constant typed twice: mass, COM, length ratio r (0.88 for the male), each DOF's stiffness, damping and torque rating, the proboscis units, wing span, area, hinges and strips. The male's muscle lengths and moment arms scale by r and forces by r³ (D30: Froude-similar body), so his muscle torques are the female's × r⁴ (0.60), as are his joint ratings; his hover wingbeat is 218 Hz / √r. The script checks that the male body spec's musculoskeletal block is the female's (one reference model).
- **D59 (2026-12-15, M7):** the fleet bindings of slots 06 and 09.
  - Slot 06: `drosophila_banc_bio_0`, profile `drosophila_melanogaster_female`, the `DrosophilaMelanogaster` body, 498 / 727. Slot 09: `drosophila_malecns_bio_0`, profile `drosophila_melanogaster_male`, `DrosophilaMelanogasterMale`, 502 / 764. Both `drosophila_senses_v1` in, `drosophila_mn_muscles_v1` out, `inference_interval_ms` 250, `channel_labels` naming the committed copy of the network's label file in `webots_world/configs`. New network ids, so the current fly brains are archived, not overwritten; the peripheral-input grants follow the ids.
  - The controller matches each regex against the whole label (`std::regex_match`), so the actuator regex is `'^MN:.*$'` (M4's proposed `'^MN:'` would match no output). The sensor regex is M4's. At start the controller now refuses a `drosophila_senses_v1` binding whose label file names another motor contract, or whose sensor or actuator regex misses a label of the file (the check runs only for that encoder); `check_shared_world_contract.py` requires that encoder for both bio profiles and checks the same, the counts and that the label file's dataset suits the body's sex.
  - `auto` resolves to `drosophila_senses_v1` for the bio body (the M3 recommendation).
  - `fly_eyes: false` keeps the two eye cameras off. Neither network has eye channels (vision waits for the sparse backend, D37), so this blinds nothing and saves their render time (M3: 5.7–9.7 ms per agent step on the laptop). It is a binding switch: remove it or set it `true` to turn the eyes on. Bindings without it keep the eyes on.
  - Both slots stay in `held_back`, so a deploy of this profile still simulates only the two NAOs until the owner releases the flies one at a time (pace). A distributed-physics world keeps held-back slots (the coordinator places every slot; the ecology supervisor prunes only in the single world), so `make_worker_world.py` drops `AARNN_SLOT_09` by default while the male body goes NaN (M7 results), and the swarmhpc role's `webots_dphys_drop` must do the same (independent review). The NaN is fixed in the engine (D60). The revert of this default, of the site-vars note and of the README note is simulation_environment f2a08b2 on `feat/fly-m7-slot09-return`. It lands in the same change as the pin of the fork release that carries the fix, because on `nm-r2027a-acoustics-3` the male still goes NaN, and `webots_dphys_drop` follows it.
  - In the shared world both bodies stand in the orchard at their PROTOs' standing heights (female at −5.1, 0; male at −4.6, −0.4, facing her). The legacy `DrosophilaBancRobot` and `DrosophilaFafbRobot` PROTOs and profiles stay for a rollback.
- **D60 (2026-12-15, M7):** the male NaN is fixed in the engine, not in the body.
  - The cause is ODE's LCP factorization update (`dLDLTRemove`, `dLDLTAddTL`). It used unit constants that do not follow the matrix scale, so it lost every digit for the male's light bodies (M7 results).
  - The body is right as it is: Froude-similar (D30), real density, the anatomy and colliders kept. Any body-side cure would have been a simplification (heavier parts, fewer contacts) and would leave the defect for every small robot.
  - The fix is neuralmimicry/webots#8 (branch `fix/ode-ldlt-remove-conditioning`: 14ee6ef9 fix, ca929d18 regression test; base `nm-r2027a` 61f6ef32). It is exact in exact arithmetic and costs nothing measurable.
  - No time-step or agent-step change.
  - The release tag (`nm-r2027a-*` publishes a release) and the pins in simulation_environment `dphys-images.yml` and swarmhpc `webots_engines.yml` are the coordinator's. The flies need that release in place of `nm-r2027a-acoustics-3` (D57).

## Outcomes & Retrospective

- **M1 (2026-12-14, laptop):** the new body stands level on six tarsi for 120 s in every stable mode, with 52 anatomically named motors, 6 passive tarsal joints, primitive-only collision and textured NeuroMechFly meshes. In torque mode, the mode the muscles will use, it costs 10.7–12.5 ms per agent step against 63.7 ms for the legacy fly in the same session. Still open from M1: the soak-host measurement (M6), the owner's review of the renders, T2/T3-specific CTr and FTi ranges, and a check of the passive parameters against Hooper et al. 2009. Nothing in the fleet uses the body yet.
- **M1b (2026-12-14, laptop):** appearance pass from the coordinator's review: glassy wings with dark veins folded over the abdomen, a female abdomen pattern, a duller palette, named bristles at the right thickness, three lens ocelli, and a head close-up without flaps or seam, with segmented antennae and a folded proboscis. The physics is unchanged (same report and physics nodes; same stance in the hold run). Still open: traced venation, an ocellar triangle, scanned antennal shapes, the wing base passing into the thorax side, the male variant, and the owner's review of the new renders.
- **M2 (2026-12-14, laptop):** the 21 current MNs drive Hill-type muscles with musculoskeletal-model forces and moment arms (16 leg MNs) or the flight muscle classes (5 wing MNs); every other joint is passive, and there is no controller tone, hash, twitch or activity lift for the new body. In the tethered probe every leg MN moves its own joint in the documented direction (off-target motion only as passive coupling ≤ 2.4 %); the sternal anterior rotators are ambiguous (mostly ThC yaw, coxa tip medial). The flight model lifts 0.92 body weights at hover kinematics with correct steering signs. Two Webots behaviours found on the way changed the body: springs pull to position 0 (joint zero is now neutral, D17) and Hinge2 axis-2 stops act with the wrong sign (hinge pairs, D18, about 1.6× the physics cost). 847 unit checks pass. Open: the cost decision (D18), the soak-host measurement (M6), the ambiguous MN directions, the power and the remaining steering MNs (M4), and a free-flight run (M5b).
- **M1c (2026-12-14, laptop):** the body has a jointed proboscis (rostrum, haustellum, labellum and two lobes; 6 motors), driven by the proboscis MN classes with McKellar's joint actions, and labellar contact sensors. In the tethered probe every proboscis MN alone moves its own joints in the documented direction (off-target ≤ 0.002 rad); the lobes report contact on a surface under the head and never without one. 53 named gustatory sites (52 in the male) sit on the labellum, pharynx, legs, wing margins and ovipositor, with counts and sources in `body_spec.json`. A Froude-similar male body (0.88 ×, dark A5–A6, rounded tip, terminalia, sex combs, male venation) is the second PROTO. Traced venation, the ocellar triangle and the scanned funiculus close three M1b gaps; the wing base stays open. The proboscis costs 36 ODE rows and about 1.2× in silent torque mode; both sexes stand level in the PD test. Open: the male controller tables and body selection (M4), the wing base (M5b), labellum force sensing (M3 if needed), the soak-host cost (M6) and the owner's review of the renders. Decided afterwards (coordinator, under the owner's rule to take the option closest to biomimicry): floor reach needs no anatomy change (the arena gets raised food drops; lowering the body or pitching the head is learned), the male tables come in M4, the wing base waits for M5b, the scanned funiculus stays, and the retraction stops move 0.10 rad down (D33).
- **M3 (2026-12-15, laptop):** the body has senses. 322 channel groups (4824 channels in the female, 4828 in the male, 4326 of them photoreceptors) follow the label rule `dros_s_<organ>_<site>_<class>[_<tuning>][_<k>]`, and each row of `sensory_channels.csv` names its BANC v888 class and male CNS v1.0 types (contract `drosophila_senses_v1`, opt-in, D44). A physical stimulus in Webots drives every channel through a receptor model, with no controller-side behaviour:
  - proprioceptors read joint angles, velocities and the strain left after the passive elements (D49);
  - tarsal and labellar touch reads contact;
  - GRNs read contact × the touched surface's substance table through each class's dose–response (D48);
  - ORNs read odour sources and hygroreceptors read wet surfaces;
  - halteres and Johnston's organ read body motion and the wingbeat;
  - two eye cameras are pooled into 721 ommatidia per eye (D46).

  In the tethered senses probe the null stimulus changes nothing. Each joint deflection, foot load, substance and light changes only the matching channels: none outside the expected organs in 12 stimuli × 2 sexes. The labellum tastes water and sucrose with the expected classes; the only strays are mechanical chatter, which the null trial shows too. With the M4 import, BANC binds 496 of 498 channels to afferents and the male CNS 493 of 502; the rest are documented absences (D50, 52 rows changed after 31144050). On the laptop the senses cost 0.2–1.2 ms per agent step without the eyes; the eyes cost 5.7–9.7 ms (scaled to the M1c baseline: 16.3–16.7 ms without the eyes, 24.7–29.0 ms with them, against 15.1 / 16.6). Still open:
  - wing-margin taste (needs a wing collider);
  - the sound field for Johnston's organ and the humidity field (M3b);
  - UV for R7;
  - abdominal tone (M4/M5);
  - the soak-host cost (M6);
  - the owner calls in the M3 results.
- **M4 (2026-12-14, laptop; review fixes 2026-12-15):** two whole-body fly networks from the connectome, generated reproducibly by `aarnn-connectome-import bio`: BANC v888 (498 sensory channels, 12,006 hidden cells, 727 MNs) and male CNS v1.0 (502, 12,007, 764). Outputs are MNs mapped to their muscles, inputs are the M3 sensory channels driven by their real afferents, and every DN acts through VNC cells (direct DN → MN synapses are real and kept). MN premotor input kept: median 0.85 (BANC) and 0.89 (male CNS); 1,310 of 1,312 and 1,314 of 1,316 DNs reach an MN; the PER, leg-sugar and odour pathways are in the network. Both load in the runner with growth on and commit newborns, and the runner keeps every imported synapse as imported (no Dale pass, scaling, plasticity or bouton pruning on them, D51, D54, D55); the laptop steps them in 135–148 ms on average with 5.9 GB peak. Each MN's label and decoder row carry its muscle's side (exit nerve; BANC laterality for the male CNS; else unresolved, D52). The size is set by the dense runner (D35): the whole VNC does not fit 8 GB on main; with PR #124 DN + AN + the whole VNC + 2,669 brain cells (18,665) fits at 6.1 GB peak and 550 ms per step. The whole CNS and vision need the sparse backend with AARNN dynamics (D37, D-SW-003). Open: the slot change and the MN decoder (M7), the neck and abdominal direction tables, the weight-scale calibration (M5), the soak-host step time (M6), and the runtime fixes that would let plasticity (per-network bound, D54) and newborn pruning (matrix synapses as boutons, D55) return.
- **M7 code (2026-12-15, laptop; nothing deployed):** the fleet controller decodes every MN label of both networks to its muscle through `drosophila_mn_muscles_v1` (D58): leg MNs drive their own leg's Hill muscles (FETi and SETi as one pool with a 0.9 / 0.1 split in BANC), the tarsal long-tendon, depressor and levator MNs their own leg's tarsal unit, the wing MNs their flight class and the proboscis MNs their class, each pool's drive shared by a documented rule; unresolved-side, neck, abdominal, femur-reductor and unclassified MNs stay inert and are logged. The male has his own muscle layer (torques × r⁴, his hover beat), the bodies use Hinge2 joints by default (D57), and slots 06 and 09 are bound to the new networks, still in `held_back` (D59). Each MN alone drives only its own muscle (unit tests over all 1,491 MNs, nine mutants caught), and in the tethered probe of both sexes each group moves only its own joints. The female costs 15.6 ms per agent step with the decoder and 18.4 ms with aerodynamics on the laptop. Found and fixed: the male body went NaN when it lay passive on its abdomen and rostrum (from M1c's D30, not M7's code; size-dependent, not cured by a shorter time step). The cause was ODE's LCP factorization update losing every digit for light bodies, fixed in the Webots fork (neuralmimicry/webots#8, D60); with it both sexes pass 5 of 5 passive starts. Open: the fork release and pin with the fix, the soak-host cost (M6), the neck, abdominal and femur-reductor direction tables, the unresolved-side MNs (D52), and the deploy itself (the owner).
