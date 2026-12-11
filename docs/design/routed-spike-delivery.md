# Routed spike delivery (M5)

Status: implemented behind `NM_SPIKE_ROUTING`, default off (broadcast).
Plan: Raspberry Pi 5 cluster viability, milestone M5.

## What changes

Each step, a layer-sharded worker publishes one `SpikeBatch` per hidden layer
it actively owns (`managed_spike_batches`). With broadcast (today, and still
the default), every batch goes to every other host of the network, and a layer
with graded cells carries its membrane voltages (8 B per cell) to all of them.

With `NM_SPIKE_ROUTING=consumers`, the output task of each network sends a
host only the layers that host reads. It sends the membrane voltages only
where they are read, and still sends one burst per destination per step.

This is a transport change only. Neurons, kernels, timing and cadence are
untouched (directive D1). The receive path is the same code as before: a batch
that arrives is staged, admitted and replayed exactly as under broadcast. The
only difference is that some batches never arrive.

## The switch

| Variable | Values | Default | Meaning |
|---|---|---|---|
| `NM_SPIKE_ROUTING` | `broadcast`, `consumers` (`routed` is accepted) | `broadcast` | Delivery mode. Unknown values log a warning and broadcast. |
| `NM_SPIKE_ROUTING_SETTLE_MS` | milliseconds | `60000` | After a placement change, deliver every layer to every host for this long. |
| `NM_SPIKE_ROUTING_DISPLAY` | `0/false/off` to disable | on | Keep delivering every layer, as broadcast does, to the output-stage owner. |

The variables are read once at node start (`SpikeRoutingConfig::from_env`,
stored in `NodeState::spike_routing`).

With routing off, the worker computes no read model and the output task
broadcasts as before. The wire bytes are identical to the previous release.
The only additions are the byte counter and an idle placement-check timer
that is disabled in broadcast mode. That makes the change safe to deploy
before anyone sets the flag.

The orchestrator now publishes each network's placement roles in
`NetworkPeerList.peer_layers`: per node, its active and backup layers, with
no neuron counts. This is a new protobuf field, so the change is
wire-compatible in both directions:
- an older worker ignores the field;
- a newer worker under an older orchestrator sees no roles and broadcasts.

## Deriving the consumers

The read model is `crate::layer_shard::LayerReadModel::from_runner`. It is
derived from the network's configuration and topology as its next step will
read them, never from an assumption that only layer L+1 consumes layer L.

For a shard computing the execution-layer range `range`, the reads of layers
outside the range are as follows.

1. **The synaptic boundary.**
   - Layer `range.start - 1` (feed-forward synapses, their delay history, STP
     and traces) and layer `range.end` (backward synapses), each with
     membrane for graded release.
   - Recurrent synapses and gap junctions are intra-layer. The weight store
     has no matrix between non-adjacent layers, so growth cannot add another
     boundary.

2. **The output source layer.**
   - All of it on the shard that computes the output stage. With biological
     I/O, that is execution layer `H`, fed by `output_source_layer`.
   - Every other shard also runs its own copy of the output stage
     (`Runner::layer_shard_output_stage_input`). Its synaptic current is
     skipped, but two inputs remain:
     - graded release of the source layer, so the shard needs the membrane
       when the layer has graded cells;
     - the AARNN output gain floor, which counts the source layer's spikes
       (spikes, on by default).
   - That local output feeds sensory feedback, the perceptual loop,
     output-driven neuromodulation, output plasticity traces, the superdense
     output rate and morphology. Its inputs are therefore delivered whatever
     reads it.

3. **Brain-wide reductions** (`Runner::layer_shard_brain_wide_reads`; spec
   6.5 still has these implicit). Every shard derives them from its own copy
   of every layer:

   | Reduction | Layers | Level |
   |---|---|---|
   | `NeuromodSignal::HiddenSpikes` (any of DA, ACh, 5-HT) | all | spikes |
   | Environmental neuromodulator drive | layers with modulatory-pool cells (`classify_modulatory_cell`, read from the kernel's own `neuromod_cell_pools` cache when current) | spikes |
   | Superdense resonance field (`aarnn_resonance_gain > 0`, `superdense_executor` builds) | all | spikes |
   | Volume transmission | layers with neuromodulatory-type cells | spikes |
   | World model | all | spikes |
   | Modulatory-cell plasticity gate | layers in the mask | spikes, plus membrane with graded plasticity |
   | Triplet plasticity (trace means of every layer) | all | spikes, plus membrane with graded plasticity |

   The world model marks every layer, conservatively. With homeostasis on
   (depth 2 or more), it reads rate EMAs rather than spikes. Remote admission
   never updates those EMAs, so no exchange reaches them; this is a
   pre-existing sharding gap, the same under broadcast. Without homeostasis
   it reads every layer's spikes. The depth controller can change the depth
   on each node at run time, so the read stays marked.

   With the superdense executor, `derive_next_global_field_events` also
   reads the hidden rate. That only feeds the resonance level, which nothing
   reads at `aarnn_resonance_gain = 0`, and the output rate, which is covered
   by item 2.

4. **Fallback to broadcast** (`Runner::layer_shard_routing_blocker`,
   `LayerReadModel::broadcast_reason`). Every shard reads every layer in full
   when the model cannot bound the reads:
   - **Structural growth** (`growth_enabled`) or **morphological growth**
     (`morpho_growth_enabled`). Each shard runs the structural processes on
     its own copy of every layer:
     - morphology evolution and synapse stabilisation read every layer's
       activity;
     - neuron removal takes the first eligible cell across all layers, which
       reshapes the boundary weights of the owned layers.
     With frozen structure, the bouton counts that drive removal never
     change, so removal no longer depends on activity.
   - **Neuron (row) shards.**
   - **The live causal transport** (`live_causal_transport_enabled`), checked
     in the output task.

   The output task logs the reason once per network.

The model is recomputed after every step, only while routing is on. The cost
is one pass over the cells, plus a classification pass while volume
transmission is on, as the kernel itself does every step. A configuration
change therefore takes effect at the next step.

## What each host is sent

`peer_layer_reads(model, role, display_feed)` decides per host from its
published role:

- **Its shard's reads.** These are `model.reads` over the runner range its
  worker uses: the hull of its active layers, or a warm-only host's backup
  layers. This mirrors `LoadNetwork`.
- **Its warm backup layers, in full** (see below).
- **With the display feed, every layer in full**, on the host that owns the
  output stage.
- **A host without a published role gets everything.** This covers an older
  orchestrator, a host not yet in the placement, and the orchestrator fallback
  target.

`routed_spike_batches` then drops the unread layers and clears `membrane_v`
where only spikes are read. A host that reads nothing of a step gets no
burst.

## Warm replicas

**Finding: warm state depends on the received batches.** A warm-only host's
runner range is the hull of its backup layers, and it is stepped:
- before each step it overwrites `last_spk_h` of its backup layers with the
  active owner's newest spikes (the legacy mirror);
- it stages remote layers around the hull like any shard.

An active host that also backs up a layer outside its range stages that
layer's batches as a remote layer: delay history, STP, traces and graded
membrane.

The test `routed_delivery_matches_broadcast_on_workers_and_warm_replicas`
withholds the backup layers from their warm copies, and the warm state then
diverges. On the warm-only host the neuromodulator levels diverge as well,
because they are computed from its warm copy of the dopaminergic layer. The
active workers' computed state does not change. Routing therefore always
sends every backup layer in full to its warm hosts. With that, warm state is
bit-identical to broadcast.

## Orchestrator-side consumers

The web UI's `/api/activity` uses `read_output_owner` and
`scan_output_owner`. Through those, the Gail mirror (inference activity), the
NAO bridge and browsers read `GetNetworkActivity` from the worker that owns
the output stage. That projection contains:
- its `last_spk_h` of every hidden layer;
- its output;
- its neuromodulator sample.

The display feed (default on) delivers every layer in full to that worker, so
its whole runner state, and therefore the projection, is what broadcast gives.

With `NM_SPIKE_ROUTING_DISPLAY=0`, the owner's copies of layers it does not
read go stale, and the projection shows stale hidden activity for them. The
output, and everything the network computes, are unaffected. The test proves
both halves.

What is unchanged:
- Sensory input to the ingress owner does not travel as hidden-layer batches.
- The orchestrator's relay of batches it receives (`relay_spike_batch`, used
  when a worker has no peer list) still relays to every host.
- The NAO sensory bridge's route is unchanged.

## Placement changes

Senders learn roles from heartbeats, every 5 s. A receiver learns its own new
range from the `LoadNetwork` command. The two can disagree for up to one
heartbeat interval. Routing covers this as follows.

- **Settle window.** When the roles a sender sees change, including the first
  observation, it delivers every layer to every host for
  `NM_SPIKE_ROUTING_SETTLE_MS`. This covers hosts still on the old placement,
  including a slow snapshot import.
- **Catch-up.** The output task also checks the roles every second between
  steps (`spike_route_tick`). When they changed, it sends each host the
  newest batch of every layer that host was not sent at that step.
  - This unblocks a lock-step worker that took its new range first and is
    waiting for a layer while its sender waits for it.
  - A host never receives the same step of a layer twice. An equal step
    would be admitted a second time, duplicating delay history.
- **Lock-step waits.** Under routing, `NM_SHARD_LOCKSTEP` waits only for the
  layers the host is sent (`lockstep_boundary_ready_for`). The wait set is
  derived with the same function the senders use, refreshed every step and
  every 250 ms during a wait.

**Residual window.** Suppose a receiver applies a new range that reads a new
layer before its sender's heartbeat shows the change. A free-running
receiver then uses its stale copy of that layer for up to one heartbeat
interval. A lock-step receiver waits instead, then gets the catch-up batch. A
receiver that newly needs the membrane of a layer whose spikes it already got
for that step runs that one step without it, because re-sending would admit
the spikes twice.

Placement changes are rare (`LoadNetwork`, rebalance), and free-running
shards are not deterministic anyway. A sender-side or receiver-side
acknowledgement of roles would close the window; that is follow-up work.

## Metrics

`Resources.spike_out_bytes_total` and `Resources.spike_out_bytes_per_s` are
new heartbeat fields. They count encoded `SpikeBatch` bytes sent by the
node's network workers, once per destination, in both modes. The
orchestrator's relays are not counted.

## Verification

All tests run in-process on one machine, under
`--features growth3d,morpho,superdense_executor`.

| Test | What it shows |
|---|---|
| `layer_shard::tests::routed_layer_shards_reproduce_single_node_execution_depth0/3` | Routed lock-step shards match single-node execution bit for bit (spikes, membranes, output, output code), 200 steps, for 8 cases (graded boundaries, tonic, gap junctions, pulse-density output, biological I/O, morphology delays, stochastic drives with perceptual feedback). Cases run with 2, 3 and one-per-layer shards over 6 hidden layers, and frames are skipped. |
| `layer_shard::tests::routed_delivery_keeps_brain_wide_biology_identical` | With plasticity, rate homeostasis, graded plasticity, triplet, hidden-rate signal, environmental drive, volume transmission, world model and modulatory gate, routed owned state (including weights and neuromodulator levels) equals full delivery over 200 steps. Delivering only the synaptic boundary breaks every brain-wide case, so each brain-wide read is real. |
| `layer_shard::tests::read_model_follows_the_synaptic_boundary`, `read_model_falls_back_to_broadcast_with_structural_plasticity` | Exact read sets, and the fallback. |
| `distributed::routed_spike_delivery_tests::routed_delivery_matches_broadcast_on_workers_and_warm_replicas` | Production worker path, as described below the table. |
| `distributed::routed_spike_delivery_tests::routed_delivery_matches_broadcast_with_triplet_plasticity` | The same placement with the profile's triplet rule on: every host reads every layer's spikes, routing withholds only membrane voltages, and results are bit-identical. |
| `distributed::routed_spike_delivery_tests::a_worker_waits_only_for_what_its_peers_send_it` | The lock-step wait set equals the send set. |
| `distributed::routed_spike_delivery_tests::routed_delivery_bytes_per_host` | The bytes measurement below. |

The production-path test (`routed_delivery_matches_broadcast_on_workers_and_warm_replicas`) runs:
- `managed_spike_batches`, `stage_incoming_spike_batch`,
  `admit_staged_ingress`, `apply_remote_layer_state` and the superdense step;
- 4 active workers and 1 warm-only replica over 6 hidden layers, where every
  active worker also backs up a layer outside its range;
- graded boundaries, backward and recurrent synapses, pair STDP with rate
  homeostasis, and a brain-wide dopaminergic environmental drive;
- 240 lock-step steps.

Per host, the rolling hashes of computed state (spikes, membranes, traces,
weights, output, neuromodulators), warm state and displayed activity are
identical, routed against broadcast, with the display feed on and off. The
negative controls also behave as expected: the display goes stale without
the feed, and warm state diverges without the warm feeds.

## Measured traffic

Measured by `routed_delivery_bytes_per_host`:
- one hidden layer per host, 64 cells per layer, depth 3;
- the layer-shard fixture network, frozen (no plasticity, no growth);
- 200 steps;
- encoded `SpikeBatch` bytes per sending host per step, counted once per
  destination;
- batches built by the production `layer_spike_batch` (the AER payload, plus
  membrane voltages for graded layers).

Routed traffic is shown without and with the display feed.

| Network | Hosts | Broadcast mean / max | Routed mean / max | Factor mean / max | Routed + display mean / max | Factor mean / max |
|---|---|---|---|---|---|---|
| Spiking only | 8 | 293 / 300 | 103 / 271 | 2.86 / 1.11 | 134 / 271 | 2.18 / 1.11 |
| Spiking only | 16 | 631 / 640 | 113 / 579 | **5.59** / 1.11 | 150 / 579 | **4.21** / 1.11 |
| Graded cells (2 of 8 per layer) | 8 | 3966 / 3987 | 1414 / 3935 | 2.80 / 1.01 | 1840 / 3935 | 2.16 / 1.01 |
| Graded cells (2 of 8 per layer) | 16 | 8494 / 8542 | 1553 / 8407 | **5.47** / 1.02 | 2049 / 8407 | **4.15** / 1.02 |

All values are bytes per host per step.

How to read the table:
- The routed mean stays almost flat with the host count, while broadcast
  grows linearly with it, so the factor grows with the number of hosts.
- On 16 hosts the mean bytes per host fall by about 5.5x without the display
  feed. That meets the plan's ≥5x on the mean. With the default display
  feed, the fall is about 4.2x.
- The max column is the host that owns the output source layer. Every host's
  local output stage reads that layer, so its traffic stays at the broadcast
  level (about 1.0-1.1x); see Limitations.
- Activity in this network is sparse (about 2.3 spikes per 64-cell layer per
  step, so batch headers dominate). In the graded network the 8 B per cell
  of membrane voltage dominates, and routing withholds most of it.
- These figures are for frozen networks. With plasticity under the profile
  defaults (triplet on), every host still reads every layer's spikes, and
  only membrane voltages are saved.

## Limitations

- **Structural plasticity disables routing.** This covers today's production
  default: distributed AARNN networks load with growth and morphological
  growth on. Routing then logs its reason and broadcasts, so there are no
  savings for those networks until M4 makes structure shard-local (topology
  transactions). Frozen networks route: designed circuits, connectome
  imports and growth-off configurations.
- **Plastic networks with the profile defaults still send every layer's
  spikes to every host.** Every biomimicry profile
  (`apply_aarnn_*_biomimicry_defaults`) sets the triplet gains above zero.
  The triplet rule scales learning by the trace means of every layer, so
  with plasticity on, every host reads every layer's spikes. Routing then
  saves only the membrane voltages of graded layers
  (`routed_delivery_matches_broadcast_with_triplet_plasticity`).
  - Frame savings need one of: frozen weights; pair-only plasticity; or the
    triplet means turned into an explicit, reduced field event (spec 6.5),
    so that hosts exchange one scalar per layer instead of whole layers.
    That last option is the natural follow-up.
- **The output source layer goes to every host.** The gain floor is the
  AARNN default, so every host's local output stage counts that layer's
  spikes, and needs its membrane too when it has graded cells. That host's
  outbound traffic does not fall. Removing this would need the non-owner
  output stage to stop running, which is a kernel change and out of scope
  (D1).
- **The display feed sends every layer to the output owner.** This preserves
  the activity projection the Gail mirror, the NAO bridge and the UI read. If
  the web UI assembled hidden activity from the layer owners instead, the
  feed could be dropped.
- **The orchestrator's relay path still broadcasts.**
- **There is a residual placement-change window** (see above).
- **The read model reflects the reads of the kernel at this commit.** A new
  brain-wide reduction must be added to `layer_shard_brain_wide_reads`. The
  brain-wide test fails for a reduction it covers, but not for a new one it
  does not know about.
