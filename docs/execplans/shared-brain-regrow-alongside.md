# Regrow the shared brain alongside the running one

This ExecPlan is a living document maintained under `.agent/PLANS.md`.

## Purpose and observable outcome

The owner decided on 12 Dec 2026 (about 16:10 UTC) to regrow the production
shared brain rather than retune it. The current brain,
`neuralmimicry-shared-snn`, grew from one neuron by stimulation alone, with no
connectome, and was never reset while the algorithms changed under it. Under
the amendment-4 NMDA retune it passed only the lenient noise-calibrated
Check A, one type (L5_Pyramidal, 0.1317) fell outside the biological NMDA/AMPA
span, its output stage is weak (0.14 / 0.28 Hz against a pooled legacy
0.89 / 0.37 Hz) and its legacy behaviour is not reproducible run to run
(about 75 % of L1 silent).

The decision: archive the current brain, then grow a new shared brain from a
founder neuron beside it, with growth on, today's algorithms and biological
NMDA ratios. Gail and the Webots NAO stay on the old brain until the new one
passes its own criteria; then they switch to the new brain and the old one is
retired (archived, not deleted). The work starts after the D7 recovery.

Observable outcome of the whole plan:

1. A second network, proposed id `shared-brain-gen2`, runs on the same
   distributed engine as the old brain, seeded from
   `configs/networks/shared_brain_gen2.seed.json`.
2. Every Gail mirror input and every Webots sensory frame admitted for the old
   brain is also delivered to the new brain (the shadow feed). The new
   brain's outputs drive nothing. The old path is never blocked, slowed or
   reordered by this.
3. The new brain is measured against the pass criteria below on a fixed
   cadence, and the results are recorded here.
4. When it passes and the owner agrees, Gail and the NAO switch to it (with
   no gap if the brain-id alias of O10 (a) is built first); the old brain
   keeps receiving copies for a rollback window, then is archived and its
   startup spec removed.

This branch (`feat/shared-brain-regrow-alongside`) delivers the code for 1
and 2 (shadow feed, off by default; seed configuration) with tests. It changes
nothing in production. Everything after that is an owner decision and an
operational step.

## Specification authority and traceability

`docs/specifications/distributed-whole-brain-emulator-v1.1.md`, and the
owner's directives recorded in the project memory.

- INV-007 (no silent drops to preserve responsiveness). The source's events
  are never dropped by this work. A shadow copy that finds its queue full is
  rejected before admission to the shadow, counted, and logged (at powers of
  two and in a five-minute summary). That is the "controlled rejection
  before admission" the invariant allows; it applies only to the copy.
- INV-014 (single authoritative owner). The new brain is a separate network
  with its own owners, backups and generation; nothing of the old brain is
  shared or copied into it.
- INV-015 (admitted peripheral sample keeps sequence and time). A frame copy
  keeps the source's session, frame sequence and step index. The shadow's
  bridge identity includes its own network id, so the copy cannot collide
  with the source's frame.
- INV-016 (side effects only from committed output). The new brain has no
  robot binding and no Gail bridge during the shadow period, so its output
  reaches no actuator.
- INV-017 (peripheral access explicit, scoped, revocable, visible). The
  shadow network receives input without a peripheral grant of its own: it
  receives exactly what the source's grant admitted, by an operator setting
  on the orchestrator that is logged when installed and revocable without a
  restart (the file form). Whether that satisfies INV-017 or a grant record
  for the shadow is also wanted is listed as an owner decision.
- INV-008 (deterministic replay) does not extend to the shadow: its copies
  arrive later than the source's input by a variable delay, so the new
  brain's history is not a replay of the old brain's. Both are live,
  growing networks; neither is a deterministic reference.
- Owner directives: growth on, always; biomimicry,
  never simplification (no kernel is reduced); Gail first on the shared brain
  (the shadow work must be invisible to Gail); the shared brain stays
  connected to the NAO and Gail (both links checked around every deploy); no
  unattended production restarts (quiet, failover-gated windows only); no
  biological cadence change without the owner's agreement (none here).

## Prerequisites and phase boundary

Before the new network is registered:

1. **D7 recovery finished.** Step E of the D7 deploy was halted. Owners
   cpu-c, cpu-a and gpu-a still run 388aa55, which ignores the
   `aarnn_nmda_gate_model` field; a warm copy of an `mg_block` network
   promoted on such a node would run the legacy gate.
2. **The Mg2+ step gate released** (if the owner keeps `mg_block`). On
   `main` the block lacks the fix that passes no outward current over a spike
   upstroke (commit `269db719` in draft PR #136, the same change as
   `ca9b03c1` on `fix/nmda-mg-block-step-gate`). Without it, cells aborted
   spikes and were pulled to a -185 mV floor in the amendment runs. It must
   be on the orchestrator and on every native node before the new brain
   starts.
3. **The old brain archived** (the owner's instruction): its D7 owner
   backups and the latest offline export copied to a dated archive directory
   on cpu-b `/home` (hard links within the store, so no extra space), with
   sha256 sums recorded here.
4. **This branch merged and released**, so the orchestrator carries the
   shadow feed.

The seed names its gate explicitly, and #136's load-time migration never
touches a configuration that names its gate. The branch was first based on
`6f98bc9a`; on 13 Dec 2026 it was rebased on `main` `c80d3593`, which carries
#136, and the seed now takes its ratios from #136's
`nmda_retune::mg_equivalent_nmda_ratio` instead of a copy of the same rule
(the committed seed is unchanged byte for byte).

Status 13 Dec 2026: #136 is merged (`c80d3593`) and its release goes to the
orchestrator and every native node, owners included, in the swarmhpc pin
deploy of that day, which covers items 1 and 2. This branch merges after
that deploy (owner's instruction).

## Scope

- `src/shadow_feed.rs` (new): setting, routes, bounded queues, copy
  construction, counters.
- `src/distributed.rs`: offering copies on the two orchestrator ingress paths,
  delivery, a separate relay lane for shadow batches, install and file watch,
  tests.
- `src/main.rs`: install the feeds at orchestrator startup.
- `src/shared_brain_seed.rs` (new) and
  `configs/networks/shared_brain_gen2.seed.json` (generated): the seed.
- This plan.

## Non-goals

- Registering, starting or placing the new brain; any change to swarmhpc,
  simulation_environment, Gail or the running cluster. Those are later
  milestones, each with the owner's OK.
- Changing the old brain, its snapshots or its owners.
- Engine work to let a distributed network add hidden layers at run time
  (see decision O1).
- Retuning any other network.

## Repository orientation

- Worktree `wt/aarnn-regrow`, branch `feat/shared-brain-regrow-alongside`
  from `origin/main` `6f98bc9a` (0.1.69).
- External input reaches the orchestrator by two paths:
  - `InjectExternalSensoryFrame` (gRPC gateway; Webots robots and the web UI):
    `DistributedNeuromorphic::inject_external_sensory_frame` ->
    `DistributedNode::admit_gateway_sensory_frame` ->
    `inject_external_sensory_payload` (prepare, then commit, at the network's
    sensory I/O bridge).
  - `StreamSpikes` batches with `layer_index = EXTERNAL_SENSORY_LAYER_INDEX`
    (Gail's LLM mirror through the control API, AER injections):
    `handle_incoming_spike_batch` stages a local copy and queues relays to
    every node that hosts the network.
- Startup networks: `NM_ORCHESTRATOR_NETWORK_SPECS` in `main.rs`
  (`build_orchestrator_startup_networks`, `load_network_config_or_snapshot`).
  The tenant's fleet-network mechanism (swarmhpc
  `continuum_tenant_aarnn_fleet_networks`) already stages a network file and
  I/O contract on the data volume and appends a spec; the new brain can be
  declared that way with no role change.
- Tests: `cargo test --locked --lib --features growth3d shadow`,
  `... shared_brain_seed`, `... relay`, `... sensory`. Build limits on the
  laptop: one cargo command at a time, `systemd-run --user --scope -p
  MemoryMax=14G nice -n 10`, target dir `~/.cache/aarnn-targets/regrow`.
- Regenerate the seed: `AARNN_UPDATE_SEED=1 cargo test --locked --lib
  --features growth3d shared_brain_seed`.

## Architecture and safety constraints

### Shadow feed

Configured on the orchestrator only; off when unset.

- `NM_ORCHESTRATOR_SHADOW_FEEDS_FILE`: a file holding
  `{"neuralmimicry-shared-snn": [{"network": "shared-brain-gen2",
  "sensory_channels": 32}]}`, read at startup and every 30 s. An empty or
  missing file switches every feed off without a restart; an unreadable file
  keeps the installed feeds. This is the kill switch and the switch-over
  flip. Mounted from a ConfigMap as a directory (not `subPath`), a ConfigMap
  edit reaches the orchestrator in about a minute.
- `NM_ORCHESTRATOR_SHADOW_FEEDS`: the same JSON inline (ignored when the file
  form is set).
- `NM_ORCHESTRATOR_SHADOW_FEED_QUEUE`: capacity of each queue (default 64,
  at most 1024).
- A malformed setting never stops the orchestrator: an entry it does not
  understand is logged as an `[alert]` and ignored; malformed JSON switches
  every feed off. Rules: no self-shadow, no chains (a shadow cannot be a
  source), one source per shadow, at most four shadows per source, and
  `sensory_channels` is required. A route whose networks are not registered,
  or whose width differs from the source's configured sensory width, is kept
  and logged.

What is copied, and when:

- Only input the source admitted. A gateway frame is offered after its
  commit at the source's bridge succeeded; a refused frame is not copied. A
  spike batch is offered after it was staged and queued for the source's
  relays.
- The offer is a `try_send` into a bounded queue. Each route has two queues,
  one for spike batches (Gail's mirror, AER) and one for frames (robots), so
  the robots' frame stream cannot crowd Gail's mirror out of the shadow. A
  full queue drops the copy and counts it; the source's path never waits.
- One drain task per route delivers copies, a waiting batch before a waiting
  frame, each queue oldest first, each delivery bounded by 2 s.
- A frame copy goes through the shadow's own placement-aware ingress
  (prepare and commit at the shadow's bridge), after a readiness check that
  does not log, so a shadow that is not yet placed or loaded is counted as
  `not_ready` rather than filling the log with "Rejecting sensory ingress"
  lines (which the D7 checks grep for).
- A batch copy is staged locally (if the orchestrator hosts the shadow) and
  queued on a separate relay lane (`RelayLane::Shadow`) with its own queues,
  drain tasks and drop counter, so a slow or unreachable shadow owner never
  sits ahead of the source's relays.
- Each copy is reduced to the source's first `sensory_channels` channels and
  decoded the way the source's bridge decodes it (`spikes_from_transport` at
  the source's width), then sent in sparse form. A sender wider than the
  source is cut to the source's channels, and so is its copy (Gail's mirror
  sends 32 channels, its configured `sensory_size`, matching the shared
  brain). A shadow with more sensory channels (a NAO+ body) gets nothing on
  the extra channels from the feed.

Residual coupling, stated plainly: the copies use the orchestrator's CPU, its
state lock (reads; the relay drain's transport bookkeeping takes the write
lock per send, as the source's does), and, when the two networks' bridges sit
on the same node, the same HTTP/2 connection to that node. The volume is one
extra frame per admitted frame and one extra batch per mirror batch, so at
most a doubling of the orchestrator's sensory RPCs. The tests below bound the
effect on the source's receive path.

Counters per route (`offered`, `enqueued`, `dropped_full`,
`dropped_closed`, `delivered`, `not_ready`, `failed`, `timed_out`) are logged
as `[shadow-feed] ...` every five minutes while copies flow, and when a route
stops.

### Seed

`regrow_seed_config()` in `src/shared_brain_seed.rs`; the committed copy is
`configs/networks/shared_brain_gen2.seed.json` (full configuration, 1,763
lines).

- Today's human profile (`NetworkConfig::default()`): the HumanBrain design,
  its five regions (left and right cortex, thalamus, hippocampus,
  cerebellum) and their cell-type distributions (cortex: L2/3 pyramidal 0.35,
  L5 pyramidal 0.25, L6 corticothalamic 0.15, PV 0.10, SOM 0.08, VIP 0.07),
  the human I/O ratio policy, growth, morphology, morphological growth and
  AARNN delays on.
- I/O: 32 sensory and 16 output channels, the old brain's contract, so the
  feed is channel for channel. Sensory input enters the first hidden layer
  and the output stage reads the last (model defaults, as the old brain).
- Two hidden layers, one founder neuron in each (O1).
- Depth tier 6 (the tenant template's); laminar axis depth-along-z (every
  layer spans both hemispheres).
- NMDA: the Mg2+ block, with each type's ratio set by the operating-band rule
  (O3). Computed for every type of the profile: 0.1643 for the presets with
  b = 0.2 (RS, FS, IB, CH) and 0.1644 for LTS; network default 0.1643. All
  inside the biological span 0.1375-0.3333.
- Deployment: distributed, sharded, scope cluster, one desired shard. The
  startup loader therefore never rewrites the file (`migrate_legacy_import`
  returns false). With two layers it also does not expand the layer count
  (it expands clumped configurations with one hidden layer to the design's
  default, six for HumanBrain), and because the seed lists its regions the
  runner does not re-apply the design's layer count either.

A distributed runner can add neurons inside its layers but cannot add a
hidden layer: `growth_may_enter_next_layer` requires the target layer to be
below `num_hidden_layers` and assigned to the runner. So the layer count the
seed registers is the layer count for the network's life. Two layers keep the
old brain's shape, which makes the comparison between the two brains layer
for layer.

Measured on the laptop (debug build, `growth3d`): driven at 20 Hz on all 32
channels, the seed grew from 2 to 9 hidden neurons in 2,500 steps (8 in
layer 0, layer 1 still its founder).

## Milestones

**M0. Archive the old brain (operations; owner confirms).** Copy the D7
owner backups of `neuralmimicry-shared-snn` and the latest offline export to
`<archive>/aarnn-shared-brain-gen1/<date>/` on cpu-b with hard links,
record sha256 sums here. Nothing restarts.

**M1. Code (this branch).** Shadow feed and seed, with tests. Done; see
Progress and Validation.

**M2. Release.** Merge #136's step gate (or the whole of #136, the owner's
call) and this branch; build the release; finish D7 step E (natives onto the
release, one host at a time, quiet windows); then the orchestrator.

**M3. Declare the new brain (swarmhpc PR; one orchestrator restart in a
quiet window, owner OK).** In one tenant change:

- a fleet entry `shared-brain-gen2`: source
  `shared_brain_gen2.seed.json` (pinned sha256 and size), I/O contract the
  same file, `num_sensory_neurons: 32`, `num_output_neurons: 16`,
  `desired_shards: 1`;
- layer pins `shared-brain-gen2: {"0": native-cpu-d, "1": native-cpu-d, "2":
  native-cpu-d}` (O6);
- a ConfigMap `aarnn-shadow-feeds` mounted as a directory on the
  orchestrator, and `NM_ORCHESTRATOR_SHADOW_FEEDS_FILE` pointing at its file,
  holding the route `neuralmimicry-shared-snn -> shared-brain-gen2` (32
  channels). The ConfigMap must not carry a checksum annotation that
  restarts the orchestrator when it changes;
- peripheral grants for the new brain beside the old ones (Gail's mirror
  principal in the control API, the Webots principal in the web UI), so the
  switch-over later needs no grant change. These admit nothing until a
  client sends to the new brain. Adding grants restarts the control API and
  the web UI (a gap of seconds in the mirror and the robots' ingress), so it
  belongs in this same window.

Check after the window: both links of the old brain (Gail
`GAIL_AUDIT_AARNN_MIRROR_RESPONSE ... accepted=true`; Webots frames
admitted), `[shadow-feed] installed`, the new brain placed on cpu-d and
reported loaded, `delivered` rising and `not_ready` flat.

**M4. Shadow period.** At least seven days. Measure on the cadence below;
record each checkpoint here. Scale out (raise `desired_shards`, add pins)
before any depth cut if its step time grows.

**M5. Switch-over trial (owner OK).** With O10 (a), the brain-id alias PR
is merged and released first. See Rollout.

**M6. Retire the old brain.** After the rollback window: remove its route
from the shadow file, its grants, its startup spec and pins at the next
release; keep the M0 archive and the final owner backups.

## Progress

- 2026-12-12 ~16:10 UTC: owner decision "regrow alongside".
- 2026-12-12 23:00-2026-12-13 00:30 UTC: M1 implemented on
  `feat/shared-brain-regrow-alongside` (draft PR). Shadow feed, seed, tests,
  this plan. Nothing deployed; no cluster state changed. Read-only look at the
  orchestrator status at 00:20 UTC (below).
- 2026-12-13 ~09:00 UTC: owner accepted the recommended decisions O1-O10 and
  said to merge after the #136 pin deploy. Rebased on `main` `c80d3593`
  (#136); the seed reuses #136's operating-band rule; the Gail-width claim
  corrected (Surprises).

## Validation and acceptance

### Code (M1)

All with `--features growth3d`, debug, on the laptop:

- `shadow_feed::tests` (12): parsing and rejection rules, width checks,
  frame and batch copies (a 128-wide AER batch reduced to 32 channels; a
  wider shadow sees only the source's channels), 1,000 offers into a full
  queue return at once (2 enqueued, 998 counted), frames never crowd out
  batches, closed queues, capacity bounds.
- `distributed::tests::shadow_feed_copies_admitted_input_clipped_to_the_source_width`:
  one worker hosts a 2-channel source and a 4-channel shadow over gRPC. A
  sparse frame admitted for the source is committed at the shadow as
  `[0, 1, 0, 0]`; a frame the source's bridge refuses is not offered; a
  mirror-style batch `[1, 3]` is staged at the source as `[0, 1]` and at the
  shadow as `[0, 1, 0, 0]`; switching the feeds off stops copies and leaves
  the source unchanged.
- `distributed::tests::a_silent_shadow_owner_never_slows_the_source`: the
  shadow's owner accepts TCP but never answers. 300 external batches: no
  receive call reaches the burst timeout and at most 3 exceed 40 ms; the
  source's owner receives the newest batch; the source's relays drop
  nothing; no shadow traffic enters the source's relay queues.
- `distributed::tests::shadow_feeds_follow_their_file`.
- `shared_brain_seed::tests` (6): the committed seed matches the builder;
  the startup loader keeps it as written; every type's NMDA ratio is inside
  the span; the band rule keeps the charge per event (`Q_mg(r') =
  Q_legacy(r)` to 1e-9 for every type); the runner builds two founders with
  the 32/16 contract and five regions; the seed grows under input.
- Regression: the existing relay and sensory-ingress tests pass. The full lib
  suite passes except `runner::tests::aarnn_s_to_h1_delay_delivery`, which
  fails the same way on `origin/main` `6f98bc9a` without this branch.

### Pass criteria for the new brain (M4)

The new brain is judged against biology and against its own reproducibility,
not against the old brain's construction. All five must hold at two
consecutive daily checkpoints after at least seven days of shadow feed.

- **P1. NMDA ratios.** Gate `mg_block`; every type's `nmda_ratio`, and the
  network default, inside 0.1375-0.3333. Read from the configuration in the
  latest owner backup. Expected to hold by construction; checked because a
  tool or migration could rewrite it.
- **P2. Cell-type composition.** For each region with at least 200 hidden
  cells, every type's fraction within three binomial standard deviations
  (and at least 0.05) of the region's distribution; inhibitory share of the
  cortex 0.20-0.30. Read from the owner backup (cell type and position per
  neuron).
- **P3. Function: Check A on the new brain itself.** The amendment-4
  protocol, offline, on a copy of the latest owner backup: patterns `uniform`
  (20 Hz) and `sparse_a`, seeds 1-3, 1,200 + 300 steps, three replicates per
  seed. Criteria:
  - output not silent: pooled output rate at or above the old brain's pooled
    legacy rate under the same protocol (0.89 Hz `uniform`, 0.37 Hz
    `sparse_a`), and every seed fires in at least two of its three
    replicates;
  - reproducible: per series (L0, L1, output) the replicate spread is at
    most `max(0.15 m, 0.208 Hz)`, where 0.208 Hz is one output spike in the
    300 measured steps; this is where the old brain failed;
  - input-responsive: the mean output rate vectors of the two patterns
    differ by more than the larger within-pattern replicate spread;
  - health (criterion 3 as pre-registered: finite steps, no layer mean of
    200 Hz or more, saturated fraction no more than 0.02), and fewer than
    half the cells of any hidden layer silent over the measured steps;
  - stable: the two consecutive checkpoints pass the noise-calibrated
    criteria 1, 2 and 4 against each other (the earlier checkpoint's
    replicates are the reference).
- **P4. Shadow delivery.** Over each day, `delivered / offered` at least
  0.99 per route, and `not_ready` flat once the brain is loaded. Read from
  the `[shadow-feed]` summaries in the orchestrator log.
- **P5. Growth and connectivity.** Every hidden layer grows beyond its
  founder within the first day; hemisphere balance of hidden cells 40-60 %;
  the human I/O ratio policy's floor holds; no hidden layer without inputs or
  outputs; the auto-depth controller holds the desired depth (6), with
  scale-out used before any depth cut; no worker panic.

Cadence: P4 and the live part of P5 (step time, depth, panics) every 30 min
from the orchestrator status; P1-P3 and the rest of P5 daily, offline, from
the 00:00 owner backup, on a host that owns no layer (not cpu-d). The early
brain is small, so the daily run is cheap; it grows with the network.

## Rollout, compatibility and rollback

**Compatibility.** With no shadow setting the orchestrator behaves as before:
the gateway handler runs the same admission code, and the only added work on
the batch path is one uncontended read lock for external batches on the
orchestrator. Workers are unaffected. The seed is an ordinary configuration.

**Switch-over (M5).** What swarmhpc shows today:

- Gail reads its bridge's `network_id` from its configuration
  (`continuum_tenant_gail_aarnn_bridge_network_id`, which mirrors input and
  output and requests candidate replies on that network). Its deployment is
  one replica with the `Recreate` strategy, so changing the id restarts Gail
  with a gap (trading included).
- The Gail role asserts that the bridge id equals
  `continuum_tenant_aarnn_startup_network_id` when
  `continuum_tenant_gail_aarnn_bridge_require_startup_network_alignment` is
  true, so pointing Gail at any other network needs that check relaxed (or
  extended to "a registered network").
- `continuum_shared_neuralmimicry_snn_network_id` also names the old brain's
  startup spec, shared workspace, web UI default and grants. It must not be
  changed to switch Gail.
- The NAO's binding (`AARNN_NETWORK_SHARED_SNN.network_id` in
  simulation_environment) is read by the Webots controller at start.

So a switch with no gap for Gail cannot be done by configuration alone.
Two ways (O10):

(a) Recommended: a brain-id alias in the control API and the web UI (both
the `web_ui` binary; all of Gail's mirror and every robot frame pass through
them). A hot-reloaded file maps (principal, requested brain id) to the
network actually served, for input, output reads and candidate requests.
Gail and the robot keep `neuralmimicry-shared-snn` in their configuration.
The switch is then:

1. edit the alias file: `gail-aarnn-mirror` and `webots` on
   `neuralmimicry-shared-snn` are served by `shared-brain-gen2`;
2. replace the shadow file's route by `shared-brain-gen2 ->
   neuralmimicry-shared-snn` (32 channels), so the old brain keeps receiving
   the same input for the rollback window (O9);
3. check both links on the new brain as in M3.

Nothing restarts. Between 1 and 2 (seconds to a minute) the old brain misses
input; the new brain misses none. Rollback is the reverse edit, and the old
brain, fed throughout, resumes where it was. This needs a separate PR (the
alias, with tests) before M5.

(b) Configuration change in a quiet window: relax the Gail assert, set
Gail's bridge id to `shared-brain-gen2` (Gail restarts, a gap of its startup
time), change the NAO binding (the Webots controller restarts, seconds of
robot ingress), then flip the shadow file as in (a) 2. Rollback is the
reverse, with the same restarts.

In both, the grants for the new brain were added at M3, so no grant change is
needed at the switch.

**Rollback of this code**: unset the shadow setting (or empty the file). The
seed is inert unless a startup spec names it.

## Risks and mitigations

- *The shadow slows the old path.* Copies are offered after the source's
  handling with `try_send`; separate queues and relay lane; tested against a
  silent owner. Kill switch: empty the file.
- *Orchestrator load.* At most a doubling of sensory RPCs; watch the
  orchestrator's CPU and the old brain's admitted-frame rate before and after
  M3 (Gail mirror accepted/rejected and latency, per the Gail-first rule).
- *Memory: every native holds a copy of every network.* The 00:20 UTC status
  showed all seven nodes holding the three networks (old brain 10,149
  neurons; nodes at 11-66 GB). The new brain's warm copies grow with it.
  Negligible for weeks (about 50 cells at the start); review at about 2,000
  hidden neurons, and retire the old brain promptly after the switch.
- *The M3 orchestrator restart touches the old brain.* The first D7 start
  re-planned placement as workers re-joined and lost the live state of two
  networks (12 Dec). M3 keeps the old brain's pins, follows the D7 runbook
  (fresh owner backups before the restart, links checked after) and runs in
  a quiet window.
- *A warm copy promoted on an old node runs the legacy gate.* Prerequisite 1.
- *mg_block without the step gate.* Prerequisite 2.
- *Fixed layer count.* Two layers for the network's life (O1).
- *Growth stalls in layer 1.* P5's first-day check; the founder in layer 1
  only receives what layer 0 sends.
- *Closed-loop competence is untested before the switch.* The shadow period
  is open loop (outputs drive nothing). M5 is a trial with the old brain fed
  for rollback.
- *Web UI stepping its own copy.* The old brain's `latest.snapshot.json` was
  written from the web UI's own stepped copy (11 Dec). Check that the web UI
  does not step a private copy of the new brain; D7 owner backups are the
  authority for its state.
- *Operations greps.* Several checks match `neuralmimicry-shared-snn` as a
  substring; `shared-brain-gen2` does not collide with it. Update the link
  checks (`brainlinks.sh` and similar) at M5.

## Surprises & Discoveries

- Corrected 13 Dec 2026: an earlier draft said Gail's text pattern is 128
  channels wide and three quarters of it is dropped. It is not: Gail's
  `text_to_spikes` encodes at the transport's `sensory_size`, 32 by the code
  default (`gail/src/config.rs`) and by the swarmhpc role default
  (`continuum_tenant_gail_aarnn_sensory_size: 32`), with no live override.
  The mirror fills the shared brain's 32 channels exactly. Giving Gail its own
  channels in a NAO+ brain is still an O4 follow-up.
- The orchestrator's startup loader expands a clumped configuration with one
  hidden layer to the design's default (six for HumanBrain), so a literal
  one-founder HumanBrain seed would start as six layers of one founder. The
  seed uses two layers for this reason. Separately, `Runner::new` re-applies
  the clumping design, including its default layer count, to a clumped
  configuration whose `brain_regions` is empty, while the orchestrator
  registers `num_hidden_layers + 1` execution layers from the configuration
  as given: a HumanBrain configuration with `"brain_regions": []` and two
  layers would be registered with three execution layers and built by the
  workers with six. Configurations that omit the field are safe (serde fills
  it from the profile's regions); the seed lists its regions.
- A distributed runner cannot add a hidden layer, so "grow from a single
  neuron" cannot include growing the layer stack on this engine today.
- `peer_id_from_remote_addr` matches a peer by its advertised listen port,
  but an incoming stream's remote port is the client's ephemeral port, so in
  practice it returns `None` and the orchestrator relays a worker's batch
  back to the worker that sent it. Not caused or changed here; worth a
  separate look.
- `send_spike_batches_to` takes the node's state write lock for transport
  bookkeeping on every send (source and shadow lanes alike).
- Gail cannot be moved to another network without a restart today: the
  bridge id is in its configuration, the deployment is one replica with
  `Recreate`, and the role asserts that the id equals the tenant's startup
  network (Rollout, O10).
- The live old brain's configuration (11 Dec copy) has
  `use_morphology: false`, the fly cell types in its type list (every
  profile receives them from `ensure_default_neuron_types`; the human regions
  never place them) and no `aarnn_nmda_gate_model` field.
- Every native node holds a copy of every network (status at 00:20 UTC);
  cpu-d and cpu-e own no layers, at 22 / 65 GB and 11 / 32 GB.

## Decision Log

Decided in this branch:

- Fan-out at the orchestrator, the single entry for both external paths;
  workers unchanged.
- Copy only what the source admitted; never wait; drop and count when full.
- Separate queues for batches and frames (Gail's mirror cannot be crowded
  out), and a separate relay lane for shadow batches.
- `sensory_channels` is required in each route (the operator states the
  source's width; it is checked against the configuration and logged).
- Base on `origin/main`, not on #136.

Owner decisions, O1-O10. On 13 Dec 2026 the owner accepted the recommended
option of each ("merge #137 with the recommended decisions after the
deploy"): O1 (a) two hidden layers of one founder; O2 `shared-brain-gen2`;
O3 (a) `mg_block` with the operating-band rule; O4 (a) 32/16 during the
shadow period, NAO+ at or after the switch; O5 the operator route is enough
for the shadow period (see O5); O6 all layers on native-cpu-d, warm copy on
cpu-e, no growth cap, review at about 2,000 hidden neurons; O7 P1-P5 for at
least seven days with two consecutive daily passes; O8 M2 and M3 in the next
release window after step E; O9 seven days with the old brain fed; O10 (a)
the hot-reloaded brain-id alias (separate PR). The options as they were put:

- **O1. Seed shape.** (a) Two hidden layers, one founder each: the old
  brain's shape, works on today's engine. Recommended. (b) Six layers, one
  founder each: the HumanBrain laminar default, more layers to place. (c) A
  literal single founder: one hidden layer for the network's life on today's
  engine (and a loader fix to stop the expansion to six), or engine work to
  add hidden layers to a distributed network at run time.
- **O2. Network id.** `shared-brain-gen2`.
- **O3. NMDA gate and ratios.** (a) `mg_block` with the band rule
  (0.1643 / 0.1644): each type passes the charge per event the human profile
  was tuned with under the legacy gate, at the biological voltage dependence.
  Recommended. (b) `mg_block` with the profile's 0.25: more NMDA charge than
  the profile was tuned for. (c) Legacy gate: not recommended (switching the
  gate later is the retune problem again). With (a) or (b), wait for the step
  gate (#136) to be released.
- **O4. I/O template.** (a) The same 32/16 contract during the shadow
  period; expand to the NAO+ body (403 / 65 in `nao_plus_body.network.json`)
  at or after the switch, at a restart (the startup I/O alignment resizes a
  snapshot to a new contract). Recommended. (b) NAO+ from the start: the
  shadow feed fills only the first 32 channels, the rest stay silent until a
  NAO+ body drives it. Either way, decide whether Gail's text input should
  get its own channels in a NAO+ brain.
- **O5. INV-017.** Is the operator-set shadow route enough, or should the
  shadow also carry a grant record? Recommended and accepted: the route is
  enough for the shadow period. It is explicit (a named route in the
  operator's file), scoped (one source to one target, the source's channels,
  input only; the shadow has no output binding), revocable without a restart
  (remove the route) and visible (logged when installed, with delivered and
  dropped counters). The peripheral grants that M3 adds for the new brain
  serve the switch-over, when clients send to it directly.
- **O6. Placement.** All layers pinned to native-cpu-d (owns nothing today,
  43 GB free), one shard while small so each backup is a whole network; warm
  copy on cpu-e; scale out before any depth cut. Whether to cap its growth
  (`max_total_neurons`) during the shadow period: recommended no cap, with a
  review at about 2,000 hidden neurons.
- **O7. Criteria and duration.** P1-P5 as above, at least seven days, two
  consecutive daily passes.
- **O8. Timing.** M2 and M3 in the next release window, after D7 step E.
- **O9. Rollback window** after the switch: recommended seven days with the
  old brain fed, then M6.
- **O10. How to switch.** (a) A hot-reloaded brain-id alias in the control
  API and web UI: no restart of Gail, Webots or AARNN; needs a separate PR.
  Recommended, given Gail first. (b) Change Gail's bridge id and the NAO
  binding: Gail restarts (one replica, `Recreate`), the Webots controller
  restarts; needs the Gail alignment assert relaxed.

## Outcomes & Retrospective

Open. M1 is complete on the draft branch; nothing is deployed.
