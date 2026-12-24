# Male CNS v1.0 (SONATA) bound to the MuJoCo fly body (17 December 2026)

The OBI SONATA build of the male CNS v1.0 (qc01:
`/home/srv-archive/connectomes/obi-malecns-v1.0/neuron-v0/MaleCNS-v1.0-NEURON-v1`)
bound to the existing MuJoCo fly body `drosophila_banc` (`sim/content/embodiments/graphs/drosophila_banc.json`,
`sim/mujoco`, `adapters/mujoco`). Generator: `aarnn-connectome-import sonata-fly-binding`
(`crates/aarnn-connectome-import/src/sonata_fly.rs`); import: `aarnn-connectome-import sonata extract --body`.

Source: male CNS v1.0 (Berg et al. 2026, Cell 189(18):5504–5526, doi:10.1016/j.cell.2026.08.015), CC BY 4.0,
as converted to SONATA by the Open Brain Institute (same node ids and annotations as the Brian2 LIF build).
Derived tables, research use.

## Files

- `joint/binding.json`: the body binding (`aarnn_sonata::BodyBinding`): the body's 424 sensory and 48 output
  labels in order, a selector per bound channel, the channel groups, the two virtual sensory populations and the
  rules (`provenance`).
- `joint/coverage.json`: what the generator found: leg motor neurons (MNs) assigned per output channel and those
  left out with the reason, the afferent pool and share of each sensory channel, and the 12,000-cell subset.
- `joint/mn_joints.csv`: one row per assigned leg MN: node id, cell and MANC type, leg, side, muscle, body
  actuator, action, the direction it turns the joint (theta sign) and the output channel.
- `joint/mapping_report.body.json`: the import report's counts, fidelity choice, weights and `body_binding`
  section (matched, virtual and unmatched channels per group).
- `smoke/joint_motion.json`, `smoke/run_summary.json`: the closed-loop MuJoCo smoke test (last section).
- `identity/`: the same for `--outputs identity` (each output label bound to its own male CNS counterpart by type),
  coverage only (`--chunk-rows 0`, no subset).

## Outputs: leg MNs by joint (`--outputs joint`, used for the smoke test)

The body has 24 leg actuators (`{l,r}{f,m,r}_{coxa,femur,tibia,tarsus}`), each reading two output channels: the
channel with the positive readout coefficient turns the joint towards +theta, the other towards −theta. Leg joints
open (extend) towards +theta on the left and towards −theta on the right; coxa promotion is +theta on the left
(`docs/research/drosophila-io-map-2026-12-14.md`, MN joint section).

Each channel is bound to the leg MNs whose muscle turns its joint in its direction:

- muscle from the MN's MANC cell type (`fly_motor::manc_type_target`, the table the M4 bio import uses);
- leg from `cell_sub_class` (`fl`, `ml`, `hl`);
- side from `side` (no leg MN carries `root_side`; leg MNs leave through the ipsilateral leg nerve, `exit_nerve`);
- muscle → joint and direction: promotor / anterior rotator → coxa promotion, remotor-abductor / posterior rotator →
  coxa remotion; trochanter, sternotrochanter and tergotrochanter extensors → femur extension (depression);
  trochanter flexors → femur flexion; tibia extensor / flexors → tibia; tarsus levator → levation; tarsus depressor
  and long tendon muscle → depression.

The body's output labels are BANC root ids of the legacy network. In joint mode they name channels only; the
report and `provenance` say so.

| leg | channels | bound | MNs |
|---|---|---|---|
| lf | 8 | 8 | 63 |
| lm | 8 | 7 | 42 |
| lr | 8 | 7 | 49 |
| rf | 8 | 8 | 58 |
| rm | 8 | 7 | 42 |
| rr | 8 | 7 | 48 |
| **all** | **48** | **44** | **302** |

The four unbound channels are tarsus levation of the middle and hind legs (`lm`, `lr`, `rm`, `rr`): the male CNS
types those levator MNs only as `MNml*` / `MNhl*`, which name no muscle. 79 leg MNs are left out:

- 53 typed `MNml*` / `MNhl*` or untyped (no muscle in the annotation; the M4 import resolves some through BANC
  cross-references, e.g. `MNml78` tarsus depressor, `MNml80` accessory tibia flexor);
- 20 femur reductor MNs (rotation about the femur's long axis; the body's femur joint is a single hinge);
- 6 sternal adductor MNs (coxa adduction; no body DOF).

In identity mode, 44 of the 48 labels have a male CNS counterpart (27 descending neurons by FlyWire type and side;
MNs by MANC type, side and neuromere). The four without one are BANC MNs whose MANC match is automatic only
(`auto:IN03A007`, `auto:IN19A015`, `auto:IN21A010`, `auto:Tergopleural/Pleural promotor MN`).

## Inputs: afferents by sense, virtual eye and range finder

| group | channels | bound to | afferents |
|---|---|---|---|
| acoustic (Johnston's organ, L/R × 150/300/600 Hz) | 6 | `cell_sub_class=auditory`, by side; dealt round-robin over the three bands | 114 |
| contact (touch front/rear/left/right) | 4 | `leg bristle` afferents: front legs (`entry_nerve=ProLN`), hind legs (`MetaLN`), left and right middle leg (`MesoLN` + side) | 768 |
| gyro (x, y, z) | 3 | haltere afferents (`cell_sub_class=haltere`), dealt round-robin | 205 |
| accel (x, y, z) | 3 | Johnston's organ wind/gravity afferents (`wind_gravity`, JO-C/E), dealt round-robin | 475 |
| camera (2 × 192) | 384 | **virtual population `virtual_compound_eye`**: no R1–R6 in the male CNS, no virtual input population, and the optic lobe is outside this subset | 0 |
| range (24) | 24 | **virtual population `virtual_range_finder`**: no fly sense organ | 0 |

Each afferent feeds one channel (dealt by node id). The virtual populations keep the body's channel list whole and
project onto nothing; the mapping report lists them under `virtual_populations` and counts them as virtual, not
matched. The frequency tuning of JO-A/B and the axes of the haltere and JO-C/E afferents are not annotated per
neuron, so those channels share a pool. The generated record's four optional `needs` sensors are not in the graph's
424 and are left out (the bridge accepts optional groups being absent).

## Subset (12,000 cells)

All 1,864 bound cells (302 leg MNs, 1,562 afferents), then the cells with the most synapses onto the bound MNs
(premotor; two thirds of the room), then the cells with the most synapses from the bound afferents, from one
streaming pass over the 124,009,421 synapse rows. Other MNs are not filled in.

| super class | cells |
|---|---|
| vnc_intrinsic | 6,579 |
| cb_intrinsic | 1,499 |
| vnc_sensory | 1,319 |
| ascending_neuron | 783 |
| descending_neuron | 634 |
| cb_sensory | 593 |
| vnc_motor | 302 |
| sensory_ascending | 256 |
| other | 35 |

6,757 premotor and 3,379 sensory-target cells. The network keeps 11,360,006 synapses (1,594,795 hidden→hidden
weights); 7,408,825 synapses onto the subset from cells outside it are left out (reported in the import notes).

## Commands

On qc01 (the crates alone; the aarnn_rust root crate is never built there):

```bash
C=/home/srv-archive/connectomes/obi-malecns-v1.0/neuron-v0/MaleCNS-v1.0-NEURON-v1/circuit_config.json
I=target/release/aarnn-connectome-import       # cargo build --release -p aarnn-connectome-import
OUT=~/sonata-runs/fly/joint
nice -n 10 ionice -c3 systemd-run --user --scope -q -p MemoryMax=16G \
  $I sonata-fly-binding --circuit $C --graph sim/content/embodiments/graphs/drosophila_banc.json \
  --outputs joint --max-hidden 12000 --out $OUT --progress
#  70 s, 0.5 GB: binding.json, coverage.json, mn_joints.csv, node_sets.json (+ fly_binding_subset),
#  circuit_config.json (the circuit with that node-set file)
nice -n 10 ionice -c3 systemd-run --user --scope -q -p MemoryMax=40G \
  $I sonata extract $OUT/circuit_config.json --node-set fly_binding_subset --no-morphologies --no-components \
  --body $OUT/binding.json --no-embed --species drosophila \
  --out $OUT/network_malecns_fly_joint.json --report $OUT/network_malecns_fly_joint.report.json --progress
#  7 min 14 s, 4.4 GB peak; 319 MB network: 424 sensory, 12,000 hidden, 48 outputs; fidelity depth 1, point cells
$I sonata-fly-binding --circuit $C --graph sim/content/embodiments/graphs/drosophila_banc.json \
  --outputs identity --outputs-table docs/research/drosophila-io-map-2026-12-14/outputs_48.csv \
  --chunk-rows 0 --out ~/sonata-runs/fly/identity
```

`--no-embed` leaves the SONATA store out of the network (no round trip; the store of a 12,000-cell selection with
11 M synapses is several GB of JSON). The fidelity ladder chose dynamics depth 1 with point cells: nothing fits the
default 10 ms/step budget at 12,000 cells, and depth 1 is the minimum learning level.

## Closed-loop smoke test in MuJoCo

The bound network drives the existing fly body (`drosophila_banc`, `sim/mujoco`) through the distributed runtime
and the TCP/AER bridge. The test only has to show that motor output moves joints.

**The 12,000-cell network did not reach the body.** The brain node did not finish loading it within the placement
wait in two runs: 20 min (4 threads), then 60 min (8 threads). Placement timed out both times. The 319 MB network
imports in 53 s (16 threads) in `runner_step_bench`. The node's startup preload first builds `Runner::new` with the
network's own configuration (12,000 cells of random initial weights and their morphology) and only then imports the
snapshot over it. That construction alone did not finish in 15 min in a bench. The fix belongs to the node preload
(`src/main.rs`, an import shell as in aarnn_rust #173); it is not part of this change.

**So the smoke test uses a 3,000-cell subset** from the same generator and import (`--max-hidden 3000`):
- the same 1,864 bound cells (302 leg MNs, 1,562 afferents), plus 757 premotor and 379 sensory-target cells;
- 1,698,107 synapses (137,147 hidden→hidden weights); 4,138,722 synapses from cells outside the subset are left out;
- fidelity depth 1 with point cells (9.85 ms/step estimated);
- generator 83 s and extraction 4 min 58 s on qc01, giving a 24 MB network.

```bash
# qc01: the same two commands as above with --max-hidden 3000 and --out ~/sonata-runs/fly/joint3k
# Config (body I/O contract): {"net": {"num_sensory_neurons": 424, "num_output_neurons": 48,
#   "num_hidden_layers": 1, "num_hidden_per_layer_initial": 3000, "max_total_neurons": 3646,
#   "p_in": 0.0, "p_hidden": 0.0, "p_out": 0.0}}
# Laptop, release aarnn_rust + tcp_aer_ipc_bridge (--no-default-features
#   --features engine_runtime,ui,robot_io,cuda), MuJoCo 3.17.0:
export NM_DISABLE_OPENCL=1 RAYON_NUM_THREADS=8 NM_AUTO_AARNN_DEPTH=0 NM_CLUSTER_NODES=1 \
  NM_AER_REFERENCE_DATA_TIMEOUT_MS=600000 AARNN_MUJOCO_DIR=~/Developer/mujoco-3.17.0
systemd-run --user --scope -q -p MemoryMax=24G bash scripts/run_sim.sh --sim mujoco \
  --robots drosophila_banc=1 --no-build --tcp-ready-timeout 3600 --headless --steps 200 --lockstep \
  --control aarnn --network-map drosophila_banc_0=network_malecns_fly_joint3k.json \
  --config-map drosophila_banc_0=network_malecns_fly_joint3k.config.json \
  --output run.json --trace trace --trace-every 5
# Baseline: the same body with no network
systemd-run --user --scope -q -p MemoryMax=24G bash scripts/run_sim.sh --sim mujoco \
  --robots drosophila_banc=1 --no-build --headless --steps 200 --lockstep --control silent \
  --output run.json --trace trace --trace-every 5
```

| run | wall | steps (2 ms) | neural exchanges | active steps | output spikes |
|---|---|---|---|---|---|
| closed loop, 3,000-cell male CNS | 6 min 13 s (load and placement about 3 min) | 200 (0.4 s) | 200 | 194 | 194 steps with spikes; 32 of 48 channels fired |
| silent baseline | 3 s | 200 (0.4 s) | 0 | 0 | 0 |

**Result: the motor output moves the joints.** The comparison takes each joint angle in the closed-loop trace and
subtracts the silent run's angle at the same step (every 5th step).
- All 24 leg joints end 0.07–0.42 rad away from where the silent body settles, with a maximum deviation of
  0.50 rad (`rf_femur`).
- The tibiae move the most: the closed loop sweeps 0.16–0.37 rad of tibia range, where the silent body moves
  0.06–0.13 rad.
- None of the four unbound channels (middle and hind tarsus levation) fired.
- Per-joint figures: `smoke/joint_motion.json`. Run counts and per-channel spikes: `smoke/run_summary.json`.

This is a mechanical smoke test (0.4 s of body time), not a behaviour test. The camera and range channels feed
virtual populations that project onto nothing. Coordinated walking needs the central pattern generators and the
descending drive that this premotor-first subset only partly contains.
