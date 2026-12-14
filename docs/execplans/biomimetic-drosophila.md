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
  - `webots_world/worlds/shared_fleet_neuroworld.wbt` places the BANC fly at `translation -5.1 0 0.028 rotation 1 0 0 1.5708`. The PROTO is Y-up, rotated into the ENU world, and stands nose-up on its wing tips.
- aarnn_rust, changed in M2:
  - `tools/drosophila-body/src/muscle.rs` reads the musculoskeletal front-leg model (`musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml` in flygym) and writes a `muscles` block into `body_spec.json`: each muscle's Hill parameters, its tendon length and moment arms r = −dL/dq on the body's own joints (13 samples per DOF over the body's range) and its action at neutral. `body_spec.json` also gains `wing` (span, area, r̂₁, r̂₂, chord strips, hinges), `com_real_mm` and `joint_zero`.
  - The PROTO puts joint zero at the neutral pose (D17) and writes every physical two-DOF joint as two HingeJoints through a light link (D18).
  - `--physical-hinge2` writes those joints as `Hinge2Joint`s instead. They need a Webots with the axis-2 stop fix (cyberbotics/webots#7191; fork `nm-r2027a-acoustics-2` or later). Without the flag the output is unchanged.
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
- [ ] Make `--physical-hinge2` the default and regenerate the committed PROTO once a fork release with the fix (`nm-r2027a-acoustics-2`) is the Webots the fly runs on. Until then the committed PROTO keeps the hinge pairs.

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

## Validation and acceptance

- **Biomimicry audit.** A script lists every output and its muscle, joint and direction, and every input and its sense organ. It fails if any output has no muscle, any device or sense organ has no neuron, any body motion has a non-neural source, or feeding or ingestion happens without MN activity.
- **Life-likeness.** The anatomy checklist renders, plus the owner's review of the renders.
- **Physics.** At most 32 ms per agent step for one fly on a soak worker. Stable for 24 h in the soak world, with no ODE errors and no memory growth.
- **Behaviour.** The M5 tests beat the shuffled controls.

## Rollout, compatibility and rollback

New names (`DrosophilaMelanogaster`, `network_drosophila_*_bio.json`) sit beside the current ones. Rollback means switching the world/config back to the current PROTOs and networks, which are archived and not deleted. The fleet switch is an Ansible change, applied in a quiet window, with the NAO and Gail links checked around it.

## Risks and mitigations

- **Physics cost.** M1 measured 10.7–12.5 ms per agent step on the laptop with the motors in torque mode, and 25 ms in position hold (see M1 results). The hinge pairs of D18 raise this: 22–23 ms in torque mode and 45 ms in hold on the laptop (M2 results), about 1.6× the Hinge2 body in the same session. At the 13 December ratio of 2.1–2.6× for the soak hosts that is about 47–60 ms, over the 32 ms budget. Not yet measured (M6). Keep the motors in torque mode once the muscles drive them (M2); do not leave a fleet fly in position hold. If a soak host misses the budget, options in order:
  1. Fix the Hinge2Joint axis-2 stop sign in the Webots fork and go back to Hinge2 joints. Done in the engine (D18): 0.6× the hinge-pair cost in the same session (15.6–16.5 vs 26.5–26.9 ms on a loaded laptop). It applies once the fly runs on the fixed Webots release; the soak-host figure still comes from M6.
  2. Fewer passive tarsal joints.
  3. A two-DOF ThC.
  4. A sparse tree solver in the Webots fork (engine work).

  `basicTimeStep` changes only with the owner's approval.
- **Scale effects.** A scaled-up fly is not dynamically identical to a real one. D3 keeps real density and Froude-scales torques, stiffness and damping, so gravity, inertia and passive forces keep their real ratios and only the time scale stretches (√8 ≈ 2.8×). The proprioceptive and muscle time constants in M2/M3 must be stretched by the same factor, or the model's reflexes will run fast relative to its body. This is documented as a known approximation (D3).
- **Passive collapse.** In M1 the body fell over in 3 s with zero torque. Much of that was the joint springs pulling toward the rig's zero pose (D17); with joint zero at neutral the silent body sags but stays up for 45 s (tilt 26°). Tone still has to come from tonic MN firing (D15): a silent or untrained network leaves the fly sagging, and probes before M4 use the tethered preparation.
- **Wing-beat approximation (D2).** The neurons control amplitude, frequency, deviation and pitch, as real MNs do. The 200 Hz cycle itself is averaged.
- **Haltere loop rate (M5b).** The network sees the body once per 32 ms agent step, about 11 real-fly ms after the √8 stretch. The haltere-to-steering reflex in a fly takes 3–5 ms, so free-flight stability may be out of reach at the current cadence. A cadence change needs the owner's approval; it is not made in this plan.
- **Male CNS connectome (D4).**
  - R1–R6 photoreceptors are largely missing (about 893 right and 501 left, against roughly 6 per column with L1–L5 at about 880–900 per side). M4 completes them by type from the column structure and documents them as reconstruction, not connectome.
  - Only 40 % of connections have both partners proofread.
  - 15 % of VNC sensory and efferent neurons are unmatched to MANC.
  - BANC cross-references point to male CNS v0.9, not v1.0.
  - No ocellar photoreceptor type was found (unverified).
- **Taste and feeding gaps.** No verified EC50 values or adaptation constants for the GRN dose–responses; no high-salt, acid or carbonation labels in BANC; no ovipositor GRNs; the AKH cells, gut and crop muscles lie outside the volume, so crop and haemolymph state are a body model.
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
- 2026-12-14 (M2): Webots joint springs pull toward position 0, not toward the initial `position`. The M1 PROTO wrote the neutral angle as the initial position, so every passive joint relaxed toward the rig's zero pose (overdamped, τ = c/k = 2.8 s, as traced) and the legs came to rest on their stops. This, as much as the lack of tone, is why the M1 passive body fell in 3 s (D17).
- 2026-12-14 (M2): Webots Hinge2Joint applies its axis-2 stops with the opposite sign to its axis-2 angle: a joint pushed past an axis-2 stop runs away with an e-fold time of 0.04 s (the stop ERP over the step) and parks near π. Mirroring the stop values moves the run-away to the true bound. The M1 joint test (D5) never pushed a joint into an axis-2 stop. It affected every ThC pitch, every CTr roll and the neck pitch (D18).
- 2026-12-14 (D18 follow-up): The axis-2 stop bug is in Webots' copy of ODE. `dxJointHinge2::getInfo1()` tested `limot2` against `measureAngle2()`, which increases in the opposite direction to the axis-2 row that `addLimot()` adds and to `dJointGetHinge2Angle2Rate()`. Upstream ODE never limits axis 2, so the sign was never checked. The fix tests the limit against `-measureAngle2()`. `WbHinge2Joint` already placed the stops for that convention. A second bug: Webots pre-estimated the axis-2 position from the rate with the wrong sign, so above about 1.7 rad per step the position jumped by 2π. That never happens in the fly.
- 2026-12-14 (M2): Hinge pairs instead of Hinge2 joints add 78 ODE rows (252 → 330 in torque mode) and cost about 1.6× in the same session (silent torque mode 23.4 vs 14.4 ms). The muscle layer adds nothing measurable.
- 2026-12-14 (M2): The musculoskeletal model's activation constants (0.1 and 0.4 ms) are 100× faster than MuJoCo's default and not physiological; Drosophila-derived constants are used instead.
- 2026-12-14 (M2): In the musculoskeletal model the sternal anterior rotator acts mainly on ThC yaw and moves the coxa tip medially; its anterior component is small.
- 2026-12-14 (M2): The NeuroMechFly wing is about 12 % smaller in area than Fry et al.'s measured wing (1.89 vs 2.16 mm²); at free-hover kinematics it lifts 0.92 body weights against about 1.26 for Fry's wing.
- 2026-12-14 (M2): Aerodynamic force at real air density on the scaled geometry scales as S³, like weight, so lift/weight is preserved, but the Reynolds number grows as S^1.5 (23× at S = 8); the real-fly coefficients are used.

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

## Outcomes & Retrospective

- **M1 (2026-12-14, laptop):** the new body stands level on six tarsi for 120 s in every stable mode, with 52 anatomically named motors, 6 passive tarsal joints, primitive-only collision and textured NeuroMechFly meshes. In torque mode, the mode the muscles will use, it costs 10.7–12.5 ms per agent step against 63.7 ms for the legacy fly in the same session. Still open from M1: the soak-host measurement (M6), the owner's review of the renders, T2/T3-specific CTr and FTi ranges, and a check of the passive parameters against Hooper et al. 2009. Nothing in the fleet uses the body yet.
- **M1b (2026-12-14, laptop):** appearance pass from the coordinator's review: glassy wings with dark veins folded over the abdomen, a female abdomen pattern, a duller palette, named bristles at the right thickness, three lens ocelli, and a head close-up without flaps or seam, with segmented antennae and a folded proboscis. The physics is unchanged (same report and physics nodes; same stance in the hold run). Still open: traced venation, an ocellar triangle, scanned antennal shapes, the wing base passing into the thorax side, the male variant, and the owner's review of the new renders.
- **M2 (2026-12-14, laptop):** the 21 current MNs drive Hill-type muscles with musculoskeletal-model forces and moment arms (16 leg MNs) or the flight muscle classes (5 wing MNs); every other joint is passive, and there is no controller tone, hash, twitch or activity lift for the new body. In the tethered probe every leg MN moves its own joint in the documented direction (off-target motion only as passive coupling ≤ 2.4 %); the sternal anterior rotators are ambiguous (mostly ThC yaw, coxa tip medial). The flight model lifts 0.92 body weights at hover kinematics with correct steering signs. Two Webots behaviours found on the way changed the body: springs pull to position 0 (joint zero is now neutral, D17) and Hinge2 axis-2 stops act with the wrong sign (hinge pairs, D18, about 1.6× the physics cost). 847 unit checks pass. Open: the cost decision (D18), the soak-host measurement (M6), the ambiguous MN directions, the power and the remaining steering MNs (M4), and a free-flight run (M5b).
