# Several networks in one distributed engine: isolation, autoscaling and scaling

Status: preregistration written 9 Dec 2026, before any of the runs below.
Results, limits and the rollout proposal are added after the runs, in the
sections marked "after the runs". The preregistration is committed on its
own first, so its git history shows it was not changed to fit the results.

## Questions

1. Can several real AARNN networks share one engine (one orchestrator and
   the same worker nodes) without affecting each other: same outputs, bounded
   latency, no stall and no leaked input or state when a neighbour is
   stopped, reset, overloaded, fed input or crashes?
2. Can the engine add nodes itself when its networks run short of compute,
   move networks onto them, and release them when they are idle, and does it
   do this before it lowers any network's AARNN depth?
3. How does a fully distributed engine with several networks scale from 1 to
   2 to 4 nodes (strong and weak scaling), and does placement follow nodes
   joining and leaving without manual help?
4. Can it host the BANC and FAFB fly connectomes, and why does the
   distributed path need 5 to 10 times the memory of `nn_tcp_server`?

The networks are used as they are. No network is reduced, pruned or given a
lower depth to make it fit; lowering depth is itself one of the things
measured.

## Order of resources (user decision, 9 Dec 2026)

When a network runs short of compute, the engine must, in this order:

1. use another node that has headroom (move the network, or a neighbour);
2. ask a capacity provider for a new node (test: Slurm `sbatch`;
   production: NMC);
3. offload eligible kernels to the distributed FPAA pool;
4. only then lower the network's AARNN depth, and log why.

Each step is logged with its reason. The FPAA pool cannot be exercised in
this test (no units are leased to the test cluster), so it is modelled as a
capacity source with a configurable number of free units behind the same
interface (`OffloadSource`); this is stated wherever it matters.

## Preregistration

### Networks

All networks are the production snapshots from gpu-a
(`/opt/aarnn-sim/aarnn_rust`) with the production `config.json`, unchanged.

| id | file | hidden layers | sensory | outputs | AARNN depth | seed | growth |
|---|---|---|---|---|---|---|---|
| celegans | network_celegans.json | 1 | 48 | 96 | 5 | 302 | off |
| nao | network_nao.json | 4 | 250 | 40 | 3 | none | on |
| hexapod | network_hexapod.json | 6 | 34 | 18 | 4 | 1337 | on |
| zebrafish | network_zebrafish.json (100 MB) | from file | | | | | |
| banc | network_drosophila_banc.json (692 MB) | 10 | 418 | 48 | 5 | | on |
| fafb | network_drosophila_fafb.json (693 MB) | 10 | 418 | 48 | 5 | | on |

Several instances of one network (for example `nao-1` to `nao-4`) are
separate networks loaded from the same file; they share nothing at run time.

### Isolation rules for the test cluster

Test processes never talk to production. Every test process runs with
`NM_DISCOVERY_DISABLE_DEFAULTS=1`, `NM_DISCOVERY_TARGETS=127.0.0.1:59999`,
`NM_MANAGEMENT_ENABLED=0`, `NM_DISABLE_OPENCL=1`, gRPC ports 51051 and up,
and a test brain id. Workers are Slurm jobs on cpu-a and cpu-e with a CPU
count (pinned by `task/affinity`) and a memory cap; the production node on
each host keeps priority (test jobs run at `nice 10`).

### E1. Isolation

Network A is `celegans`. Its sensory input is the deterministic probe
stimulus `NM_PROBE_STIMULUS=celegans=11:150`: on each step without an
external frame, sensory neuron i spikes when `splitmix64(11, step, i) mod
1000 < 150`. The input is a function of A's own step index only, so two runs
see the same input whatever else runs. For each step the worker keeps a
digest of A's hidden, output and sensory spikes (64-bit FNV-1a, per step,
last 128 steps), which `aarnn-multinet-probe record` collects.

Depth control is off for E1a to E1c (`NM_AUTO_AARNN_DEPTH=0`), so every
network runs at its configured depth. The depth controller is a known
coupling between networks (it lowers a network's depth when its step takes
longer, which co-resident load causes); E1d measures that coupling and E2
tests the fix.

Runs (one worker W1, 8 CPUs, on cpu-a, plus the orchestrator):

- E1a: A alone, twice (R1, R2). Record steps 1 to 3000.
- E1b: A together with B = `nao`, C = `hexapod`, D = `zebrafish` on the same
  worker W1, twice. Record A's steps 1 to 3000.
- E1c: as E1b, with perturbations of B only while A is recorded: inject
  seeded input into B (50 Hz, 30 % of B's sensory neurons, 20 s), stop B,
  start B, reset B, overload (inject into B, C and D at 200 Hz, 50 %, 20 s),
  and crash B (`NM_FAULT_PANIC_AT=nao:<step>` makes B's worker panic at that
  step).
- E1d: production depth control (`NM_AUTO_AARNN_DEPTH=1`, target 10 ms per
  step): A alone and A with B, C and D, recording A's depth and digests.

Metrics and pass thresholds:

- I1 determinism baseline: share of steps 1 to 3000 whose hidden, output
  and sensory digests are equal in R1 and R2.
- I2 identity: the same share between R1 and each E1b and E1c run.
  If I1 is 100 %, the pass condition is I2 = 100 % (bit-identical) for every
  E1b and E1c run. If I1 is below 100 % (the engine is not bit-reproducible
  even alone), the pass condition becomes statistical: per 100-step block,
  A's mean hidden spike count; the 95 % confidence interval of the
  difference between the co-resident and the alone block means (Welch)
  must lie within plus or minus 5 % of the alone mean, and the alone-versus-
  co-resident difference must not exceed the R1-versus-R2 difference.
- I3 no leaked input: A's sensory digest equals R1's at every recorded step
  of every E1b and E1c run (pass: 100 %). This holds even if I2 falls back
  to the statistical test, because A's input depends only on its step.
- I4 no stall: no interval over 2 s without progress in A's step counter
  during any perturbation, including B's crash.
- I5 latency: A's median step rate with B, C and D present is at least
  0.67 times its median rate alone, and A's 95th percentile step compute
  time stays within the engine's real-time target (10 ms).
- I6 crash containment: after B's injected panic, the worker process keeps
  its PID, A keeps stepping, and B is placed again and steps within 60 s.
- I7 accounting: every status sample lists, for every network on every
  node, its step count, step compute time (moving average and total) and
  AARNN depth, next to the node's resident memory and CPU use. Per-network
  memory is reported as the rise in the worker's resident memory when that
  network is loaded on its own.
- E1d is descriptive: it is expected to show A's depth falling with B, C and
  D present (a failure of isolation under the old behaviour).

### E2. Autoscaling

The orchestrator runs the capacity policy (`NM_AUTOSCALE=1`) with the
command provider: scale-out runs `sbatch --parsable` of a worker script
(cpu-e first, then cpu-a) and returns the Slurm job id as the ticket;
scale-in runs `scancel <ticket>`. Depth control is on with the production
behaviour (it lowers depth unless the orchestrator holds it). The FPAA pool
is modelled with 0 free units in E2a and 2 free units in E2b.

Settings: target step 10 ms, overload sustained for 15 s, cool node below
0.6 of target, cooldown 30 s, scale-in after 90 s idle, 1 to 3 nodes (E2a)
or 1 node (E2b, to reach the FPAA and depth steps).

- E2a: one static worker W1 (4 CPUs) starts with `nao-1`, `nao-2`,
  `hexapod-1`, `hexapod-2`. After the policy settles, all but one network are
  stopped, and the run continues until scale-in has finished.
- E2b: one static worker, maximum one node, the same four networks: the
  policy can only offload to the modelled FPAA pool and then permit depth.

Pass conditions:

- A1: no network's depth is lowered before the policy has tried every
  earlier step: in E2a, the first `scale_out` event comes before any
  `permit_depth` event and before any depth reduction (depth reductions
  stay 0 while nodes are below the maximum).
- A2: the provisioned worker joins and at least one network moves onto it
  with its live state (its step counter continues from the handoff step).
- A3: afterwards no network stays overloaded, or the node maximum is
  reached and only then depth is permitted.
- A4: after the load drops, the provisioned worker is drained and released
  (its Slurm job ends) and every network still runs.
- A5: the metrics endpoint shows the scale-out, migration and release
  counts, the overloaded and held networks, and the utilisation ratio.
- E2b: the order of events is `fpaa_offload` then `permit_depth`, and depth
  falls only after `permit_depth`.

### E3. Scaling

Workers are Slurm jobs with 4 CPUs each. Depth control is off, so each
step does the same work whatever the node count. Placement waits for all
workers (`NM_PLACEMENT_MIN_NODES=n`), so the starting placement is spread.
Each configuration runs three times from fresh processes. Rates are measured
from 30 s to 150 s after every network has stepped.

- Strong scaling: 8 networks (`nao-1..4`, `hexapod-1..4`) on n = 1, 2, 4
  workers. Measures: aggregate network steps per second X(n), each network's
  step time, speedup S(n) = X(n)/X(1) and efficiency E(n) = S(n)/n.
- Weak scaling: 2 networks per worker (`nao-k`, `hexapod-k`) on n = 1, 2, 4.
  Weak efficiency W(n) = mean network step rate at n / mean at 1.
- Placement dynamics: one worker with the 8 networks and the policy on
  (provider `none`, so only moves); workers 2, 3 and 4 join 90 s apart, then
  worker 4 is stopped.

Confidence intervals: 95 %, t distribution over the three repeats; ratios use
the delta method on the two means.

Pass conditions: E(4) at least 0.7; W(4) at least 0.8; after each join at
least one network moves to the new worker within 120 s while any network is
over target; after the leave, every network steps again within 60 s.

### E4. Large networks

BANC on one worker on cpu-a, memory-capped at 16 GB, three ways:
(a) the distributed worker as deployed (it preloads the file; the
orchestrator holds only the configuration, because the snapshot is over
256 MiB); (b) as (a) with `NM_REALTIME_IPC=1`, which turns morphology off as
`nn_tcp_server` runs it; (c) as (b) with `MALLOC_ARENA_MAX=2`. Measures:
peak and steady resident memory, load time, step time. Pass: BANC is hosted
and steps within 16 GB in (a). FAFB is tried only if BANC (a) stays under
8 GB, since FAFB needed twice BANC's memory in `nn_tcp_server` (3.9 GB
against 1.95 GB on gpu-a); otherwise the blocker is stated with the fix.

## Changes to the engine

Gaps found while reading the code before the runs, and what this branch does
about each. Every change is off or behaviour-preserving unless stated.

| Gap | Effect before | Change |
|---|---|---|
| A panicking network worker exited the whole node (`EXIT_WORKER_PANICKED`) | one network's bug killed every co-resident network on that node | the node unloads only the panicked network; the orchestrator sees it vanish from the heartbeat and places it again. `NM_EXIT_ON_NETWORK_PANIC=1` restores the old exit |
| AARNN depth controller acts per network on its own step time | a neighbour's load lowers another network's depth, so its biology changes | the orchestrator can hold depth (`aarnn_depth_hold_networks` in the heartbeat response, 30 s lease) while it adds compute; depth drops only when the capacity policy permits it |
| No way to add nodes; single-target networks never move when a node joins | more nodes did not help networks already placed | capacity policy (`src/autoscale.rs`, `NM_AUTOSCALE=1`): other node, then new node through a `CapacityProvider`, then FPAA pool, then depth; scale-in of idle provisioned nodes; Prometheus metrics |
| Moving a network sent the startup snapshot | a moved network lost its learned state | exact stop-copy-start handoff: the source pauses the network and returns a live snapshot (`pause_for_handoff`), the target starts from it |
| Initial placement chose the best node for every network in one pass | all networks of a pass landed on one node (seen in the earlier cluster test: all three on gpu-b) | new placements are spread (`capacity / (1 + networks already projected there)`); networks already running keep their node |
| First node to join after an orchestrator start took every network | same | optional placement quorum `NM_PLACEMENT_MIN_NODES` with `NM_PLACEMENT_QUORUM_WAIT_S` (default 1 node: unchanged) |
| A node told to run a large (preload-only) network it had not preloaded built an empty network from the bare configuration | the connectome was silently replaced by a random network of the same shape | the orchestrator only places a preload-only network on nodes that report it; otherwise it logs and waits. With the D7 owner backups holding a restore point for every layer, nodes load from the backups instead and the guard does not apply |
| No per-network accounting | no way to see which network uses a node | each network reports step compute (moving average and total), steps, current and configured depth, depth reductions and holds in the heartbeat; `GetSystemStatus` lists them per node |
| No per-step evidence of a network's activity | isolation could not be checked step by step | each worker keeps per-step digests of a network's hidden, output and sensory spikes (`GetNetworkActivity.step_digests`) |
| No reproducible input | runs could not be compared | opt-in deterministic probe stimulus `NM_PROBE_STIMULUS`; opt-in fault injection `NM_FAULT_PANIC_AT` / `NM_FAULT_PANIC_FILE` |
| All networks on a worker share one Rayon pool | a heavy network's parallel jobs queue ahead of a light network's many times per step; measured below: a 50-fold slowdown and 40 s stalls of a 302-cell network beside a 2,032-cell one | opt-in per-network pools `NM_NETWORK_THREAD_POOLS=1`, sized by `NM_NETWORK_THREADS` (`N` or `id=N,...`) |
| Rayon worker threads draw from unseeded random generators | a network's run is not reproducible, and in the shared pool one network's draws shift another's | a network given a one-thread pool (`NM_NETWORK_THREADS=<id>=1`) runs its whole step on the thread the Runner seeds |
| The heartbeat's step-time average is sampled at random points of a spiky series (a few long morphology or growth steps) | it over-states load several times (hexapod: 114 ms median sample, 20 ms true mean) | the policy uses the mean step compute between its ticks (cumulative compute over steps) |
| (Round 2) A handoff's live-snapshot request had 2 s to open its stream | the source must finish its current step and export the whole state first; both handoffs of hexapod in E2a timed out | a handoff gets `NM_HANDOFF_SNAPSHOT_TIMEOUT_S` (default 120 s); ordinary live snapshots keep 2 s |
| (Round 2) The placement override for a moved network applied only to single-target networks | networks with the default or a sharded deployment (all the test and production files: `distributed`, `sharded`, 1 shard) stayed on the old node after a successful handoff, paused there | a moved network is placed whole on its new node whatever its deployment |
| (Round 2) Nothing checked that a moved network started on its new node | a failed load would leave it stopped | after a handoff the orchestrator waits up to `NM_HANDOFF_LAND_TIMEOUT_S` (default 180 s) for the new node to report it (`landed` event), else places it back on the old node from the state it holds |
| (Round 2) The depth hold came after the policy's sustain window and only for networks it had seen over target | workers lowered depth 9-13 times per network in E2a without any permit | while the policy acts, the heartbeat holds every network's depth except those the policy permitted (`aarnn_depth_hold_all`, `aarnn_depth_permit_networks`); a worker started with `NM_AARNN_DEPTH_HOLD_DEFAULT=1` holds from its first step, before its first heartbeat |
| (Round 2) Nothing stopped placement during a measurement | networks moved while E3 measured | `NM_PLACEMENT_FREEZE_FILE`: while the file exists, the orchestrator places, moves and reloads nothing and the policy acts on nothing |
| (Round 2) A network placed on one worker ran on others as well once a slow load finished | the same network stepped on up to three workers | a worker that runs a network placed whole on another node that runs it gets `UnloadNetwork`; after a handoff lands, the old node unloads its paused copy |
| (Round 2) A single-target network still loading was placed again on each pass | copies on several workers, none on others, placement never settled | a single-target network that no node reports yet keeps its node for the primary load grace (`NM_PRIMARY_LOAD_GRACE_SECS`) |
| (Round 2) Placement read a network's deployment from the snapshot the orchestrator holds, so `execution_modes` in a startup spec never applied to a network loaded from a file (and loading turns an individual-only file deployment into `distributed` + `sharded`) | with `desired_shards` 1 the sharded planner gave every network the one highest-capacity node: in every E3 attempt, round 1 included, the first placement put all 8 networks on one worker | a deployment the spec sets is written into the held snapshot as well (test: 8 networks spread 4/4 over two equal nodes) |
| (Round 2) The modelled FPAA pool did not count units in use; a just-released node could be a migration target | one unit served four networks; a drain chose a released node | `free_units` takes the number already offloaded; released nodes are not targets |
| No safe way to try the policy on a live cluster | | `NM_AUTOSCALE_DRY_RUN=1`: proposals are logged as `proposed_<action>` events; nothing moves and no depth is held |
| (Non-blocking loading, PR-5) A large network could be placed beside the shared brain's primary while another node had room | loading or running a 330 MB fly next to the brain that serves Gail and the NAO took its memory, import threads and lock time | node sharing (N5, `src/node_sharing.rs`): a new placement of a large network (`NM_PLACEMENT_LARGE_NETWORK_MB`, default 64, or `NM_PLACEMENT_LARGE_NETWORK_NEURONS`, default 50,000; 0 turns a criterion off) avoids the nodes that host a protected network's primary (`NM_PLACEMENT_PROTECTED_NETWORKS`, default `neuralmimicry-shared-snn,shared-brain-gen2`; `none` turns it off) when another node can take it. Room is judged for the whole load, because every shard and warm-copy node receives the whole payload: 80 % of a node's reported headroom above the warn band, less the loads queued there (every load command not yet applied, from any pass, at its estimated load footprint). A node with room now comes first; then a node that will have room once its queued loads are done: its usable memory, plus what its running imports have taken since its last heartbeat with no load running (that sample less the runners of loads applied since while others ran, since a worker starts its next load as soon as one ends; the sample records the copies it covers, those reported when it was taken plus each applied load's, so a rejoin between two loads does not hide the first one's runner; at most the imports' peaks; with no sample, only imports still queued, at their peaks), less what every queued load's runner keeps once applied (estimated from the checkpoint; unknown: its peak; nothing for a reload of a network the node runs, which replaces its runner, unless the running copy has under half the payload's neurons over the layers it reports: a full checkpoint loaded onto a small copy, such as a worker started from its configuration alone, keeps its whole runner, while a copy that grew past the stored payload, which goes stale as copies grow and D7 refreshes come from owner backups, is still replaced), covers the load (its worker's load budget queues the load and then starts it alone; logged). The brain's node is shared only when no other node could hold the load even then, or with one node (logged), and then the load goes to the nodes with the most room (the brain's node, unless it has none either), not by score to a node without room. Loads queued earlier in the same pass count as well, whatever network they load. A node keeps its idle sample when it rejoins and loses it when it is evicted. The network's `max_concurrent_networks` holds among the nodes off the brain's, but N5 comes first: when every other node with room is at that limit, the network goes over it there rather than share the brain's node (infrastructure autodetect sets the limit to the host count, warm copies included). An empty `NM_PLACEMENT_PROTECTED_NETWORKS` means the default list, an unparseable number falls back to its default with a warning, and the policy is logged once at startup. Protected networks are placed first in a pass. The brain's node comes from its placement, else the node running it, its recorded placement or its layer pins, so a fly registered before the brain's checkpoint still avoids it. Pins, overrides, the IPC owner, current placement and affinity come first: nothing running is moved, so N5 cannot oscillate. A node that runs a network, or holds its placement, has room for it (its own footprint is already in the node's memory or promised to it), so a running fly's verdict does not flip as its import lands, and each verdict is logged once, when its kind or the avoided nodes change. A large network's primary that is still importing is not judged stale at the load grace when only protected nodes run the network (a warm copy, for example after the autonomous scale-out): the stale rule would promote that copy beside the brain and drop the import. The primary keeps its layers while its load is queued and its node heartbeats with loads running, at most the D7 import cap (`NM_PRIMARY_RESTORE_IMPORT_CAP_SECS`, default 30 min). A node that hosts a protected network's primary gets no load grace: if it falls silent while loading, the brain fails over at the heartbeat timeout. A layer-planner pass of 100 ms or more is logged, since it runs under the cluster lock |

The probe tool `src/bin/aarnn-multinet-probe.rs` records, compares, injects
and samples; all numbers below come from it.

## Setup

- **Hosts.** cpu-a (46-core Qualcomm Falkor, 63 GB) and cpu-e (same CPU,
  31 GB), Ubuntu 24.04, kernel 7.0.0-1025. Both also run their production
  `aarnn-node` (cpu-a used about 27 cores and 12 GB, cpu-e about 18 cores and
  10 GB during the runs) and a llama-server. Test processes ran at `nice 10`,
  so production kept priority; the timing numbers below are therefore taken
  on shared, busy hosts and vary with production load.
- **Processes.** Orchestrator and workers are Slurm jobs (`task/affinity`
  pins each to its CPU count). Slurm here does not enforce `--mem`
  (`proctrack/linuxproc`), so each launch script kills its process if
  resident memory passes a cap (`scripts/qa/multinet/common.sh`); the large
  network run also stops if the host's `MemAvailable` falls under 8 GB.
- **Isolation from production.** `NM_DISCOVERY_DISABLE_DEFAULTS=1`,
  `NM_DISCOVERY_TARGETS=127.0.0.1:59999`, `NM_MANAGEMENT_ENABLED=0`,
  `NM_DISABLE_OPENCL=1`, ports 51051 and up, brain id `mn-test`. Nothing
  pointed at the production orchestrator.
- **Build.** This branch (`aarnn_rust` 0.1.66), `cargo build --release
  --all-features` on cpu-a (Rust 1.92.0, aarch64), the same feature set as
  production.
- **Harness.** `scripts/qa/multinet/`: launch scripts (`orch.sh`,
  `worker.sh`, `ctl.sh`), the Slurm capacity provider (`scale_out.sh`,
  `scale_in.sh`), one driver per experiment (`e0.sh` calibration, `e1.sh`,
  `e2.sh`, `e3.sh`, `e4.sh`) and small summarisers (`summ.py`,
  `e1_analyse.py`). Recording, comparison, status sampling and injection
  are done by `aarnn-multinet-probe` (Rust). The hosts come from
  `multinet.local.env` beside the scripts (copy `multinet.example.env`).
- **Compute signal.** Per-network step time is reported two ways: the
  heartbeat's moving average (what the depth controller uses) and the mean
  over a window (cumulative compute divided by steps). The moving average
  is sampled at random points of a very uneven series (most steps take a
  few ms, a few take seconds), so the tables use the windowed mean.

## Results

**In short.**

- **What a network computes is isolated.** Network A's activity beside
  three other networks (one 7 times its size) differed from A alone by no
  more than two alone runs differ from each other (about 1-3 %); the one
  exception (-3.5 %) had only 3 matched blocks. Its input never leaked (all 9,507 steps
  equal with per-network pools; 2,613 of 2,614 with the shared pool).
  Isolation is shown statistically: the engine does not repeat itself bit
  for bit even with one network alone.
- **A crash is contained.** A panic injected into B unloaded only B; the
  worker kept running A, C and D (four runs). In both pooled runs B was
  placed again and stepping within 40-46 s; in the shared-pool runs B had
  not stepped again by the end of the 50 s recording.
- **Speed is not isolated with the shared pool** (A stalled 40-55 s and
  fell from 127 to 0 median steps/s). With per-network pools the stalls are
  gone, but A runs at 0.6 of its alone rate, because morphology still uses
  the global pool and the CPUs are over-subscribed.
- **Autoscaling works end to end (round 2).** The policy asked for a node
  before anything else. The Slurm provider started workers that joined in
  under 30 s, and networks were handed over (25-49 MB in 1-4 s) and ran on
  the added nodes. Every move in the last two runs landed (10 of 10, 0
  errors), and idle added nodes were drained and released. FPAA came before
  depth when no node could be added, and depth fell only for networks
  given a permit: with the policy on, no worker lowered depth without one.
  In round 1 no network ended up on an added node, and workers lowered
  depth on their own.
- **Scaling: linear to 2 workers, then limited by the networks (round
  2).** With per-network pools and an even, frozen placement, the same 8
  networks ran at 225, 449 and 504 steps/s on 1, 2 and 4 workers: E(2) =
  1.00 [0.89, 1.10], but **E(4) = 0.56 [0.48, 0.64], below the registered
  0.7**. Weak scaling reached **W(4) = 0.82 [0.62, 1.02]**, at the
  registered 0.8 as a point estimate but not with confidence. The limit is
  the networks, not the engine: a whole network's step is mostly serial,
  so it gained only 12 % from a second CPU. At 4 workers it ran at 0.88 of
  its rate with the same load on one worker. Scaling a fixed set of
  networks further needs networks split across workers in lock step, which
  the sharded mode does not do yet.
- **BANC runs in the distributed engine** within 16 GB (7.8 GB steady with
  real-time IPC, 2.6 steps/s; 9.7 GB as deployed, no completed step in
  2 min). FAFB was not tried.

Deviations from the preregistration, decided before looking at the
outcome they affect:

- E1 ran twice: first as registered but on cpu-e (cpu-a was building), with
  the one Rayon pool every worker had until now ("shared pool"); then, after
  the shared pool turned out to be the main coupling, again on cpu-a with
  per-network pools (`NM_NETWORK_THREAD_POOLS=1`, A given one thread, the
  others eight; "pooled"). Both are reported.
- `NM_DISTRIBUTED_AUTOSTART=0` did not keep networks paused, so every network
  started stepping when it loaded and A had run some steps before recording
  began. Runs therefore cover different step ranges. Every comparison below
  uses only 100-step blocks that both runs recorded (at least 50 steps each),
  so the two sides saw the same steps and the same input. The registered
  Welch interval is computed on these matched blocks; a paired interval over
  the same blocks is given as well.
- The capacity policy's actions are named `fpaa` and `depth_permit` in the
  code and metrics (registered as `fpaa_offload` and `permit_depth`).
- E2's scale-out target was cpu-a instead of cpu-e (cpu-e was busy with E3).

### E0. Cost of each network alone (cpu-e, one worker, 4 CPUs)

| Network | Cells at start | Steps/s | Mean step compute | Rise in worker memory |
|---|---|---|---|---|
| `celegans` (A) | 302 | 74.5 | 10.0 ms | 56 MB |
| `nao` | (body circuit) | 63 | 12.9 ms | 86 MB |
| `hexapod` | (body circuit) | 43.6 | 19.9 ms | 77 MB |
| `zebrafish` | 2,032 | under 1 | seconds, up to 49 s | 364 MB; loads in about 6 min |

An idle worker holds 29 MB. The rise is the worker's resident memory at the
end of a 2-minute run minus its value before the network was placed.

The step time of every network is very uneven: most steps take a few
milliseconds and a few (morphology, growth, contact detection) take seconds.
Means and medians differ by up to 20 times.

### E1. Isolation

**I1, determinism alone.** The engine is not bit-reproducible even with one
network on one worker. In R1 against R2 (shared pool, 14,380 common steps),
A's sensory digest was equal at every step, its output digest at 80 % of
steps, and its hidden digest at 3 steps; the hidden activity diverges at
step 4. Giving A a one-thread pool, so its whole step runs on the thread
whose random generator the Runner seeds, did not change this (P-a1 against
P-a2: still divergent from step 3, while the input frame digest was equal at
all 14,327 steps). The remaining source is not found (candidates: the
morphology thread, hash-map iteration order, growth decisions tied to wall
time). Under the registered rule the identity test I2 therefore falls back
to the statistical test. The alone-against-alone difference itself is
2.8 % of A's mean hidden activity (paired 95 % CI 2.5 % to 3.0 %; Welch CI
0.9 % to 4.6 %), so two runs of one network alone differ by about 3 %.

**Shared pool (cpu-e, 8 CPUs).** A next to `nao`, `hexapod` and `zebrafish`:

| Run | Matched blocks | A's hidden activity, change against alone | Welch 95 % CI | Paired 95 % CI | A's sensory digest equal | A's median steps/s (alone 127) | Longest stall |
|---|---|---|---|---|---|---|---|
| R2 (alone) | 144 | -2.8 % | -4.6 to -0.9 % | -3.0 to -2.5 % | 14,379 / 14,379 | 128 | 5.0 s |
| E1b-1 | 3 | -3.5 % | -7.1 to +0.1 % | -6.8 to -0.2 % | 335 / 335 | 0 | 40 s |
| E1b-2 | 8 | 0.0 % | -1.4 to +1.3 % | -1.0 to +1.0 % | 793 / 793 | 0 | 55 s |
| E1c-1 | 8 | +0.1 % | -18.3 to +18.5 % | -0.5 to +0.7 % | 758 / 759 | 0 | 46 s |
| E1c-2 | 7 | 0.0 % | -20.7 to +20.6 % | -2.0 to +1.9 % | 727 / 727 | 0 | 46 s |

(E1c covers A's first 800 steps, where its activity still climbs from block
to block; that inflates the Welch interval, which ignores the pairing. The
paired interval is the sharper test.)

- What A computes did not change measurably beside the other networks:
  three of four co-resident runs differ from the alone run by less than the
  two alone runs differ from each other. E1b-1, with only 3 matched blocks,
  is the exception (-3.5 %, Welch interval just past -5 %).
- A's input never leaked: its sensory digest equalled the alone run's at
  every common step except one step in E1c-1 (not investigated).
- A's speed did not survive: its median rate fell from 127 steps/s to 0
  (it advanced in bursts between stalls of 40 to 55 s), and its median step
  compute rose from 7-9 ms to 380-530 ms. I4 (no stall over 2 s) and I5
  (rate at least 0.67 of alone, p95 within 10 ms) fail. The cause is the
  shared Rayon pool: each of A's parallel sections queues behind
  `zebrafish`'s and `nao`'s jobs.
- Crash containment (I6): in both E1c runs B's injected panic unloaded only
  B; the worker process kept its PID and did not exit, and the orchestrator
  logged `Node w1 no longer reports assigned network nao; placing it again`.
  A did not step in the 50 s after the crash, the same starvation as in
  E1b, and B had not stepped again by the end of the recording, so the 60 s
  re-placement part of I6 is not shown in the shared-pool runs.
- Accounting (I7): every status sample (152 per run) listed every network's
  steps, step compute and depth next to the worker's resident memory and
  CPU. Worker memory: 113-123 MB with A alone, 657-841 MB with all four.

**Per-network pools, step only (cpu-a, 8 CPUs, build 4928).** A in a
one-thread pool, each other network in an eight-thread pool:

| Run | Matched blocks | A's hidden activity, change against alone | Welch 95 % CI | Paired 95 % CI | A's input frame and sensory digest equal | A's median steps/s (alone 100) | p05 steps/s | Longest stall (alone 4.2 s) | A's step compute p50 / p95 |
|---|---|---|---|---|---|---|---|---|---|
| P-a2 (alone) | 143 | -1.3 % | -3.1 to +0.6 % | -1.5 to -1.1 % | 14,327 / 14,327 | 100 | 63 | 4.5 s | 7.9 / 9.8 ms |
| P-b1 | 95 | -1.2 % | -3.2 to +0.8 % | -1.5 to -0.9 % | 9,507 / 9,507 | 62 | 41 | 4.5 s | 14.2 / 16.0 ms |
| P-c1 | 0 (see below) | | | | | 59 | 40 | 4.5 s | 14.1 / 17.6 ms |

(P-a1, the reference, ran at 6.5 / 10.1 ms.)

- A's activity beside the other three networks differs from the alone run
  by 1.2 %, the same as the alone runs differ from each other (1.3 %), and
  both intervals lie well inside plus or minus 5 %. I2 (statistical) passes.
- A's input never leaked: input frame and sensory digests equal at every
  one of 9,507 common steps. I3 passes.
- The stalls are gone: A's longest pause is 4.5 s co-resident and 4.2 s
  alone, both A's own occasional morphology steps (I4's 2 s bound fails
  for A alone too, so it cannot separate co-residence from A's biology).
- A runs at 0.59-0.62 of its alone rate: the 8 CPUs are shared by 1 + 3 x 8
  pool threads, and the profiling below shows most of the load was still in
  the global pool. I5 (0.67) fails narrowly; the p95 part fails (16-18 ms
  against 10 ms).
- **Crash containment, pooled (P-c1):** B's injected panic unloaded B only;
  the worker kept its PID; the orchestrator placed B again; B was loaded
  35 s and stepping 40 s after the crash. A kept stepping throughout the
  crash and the reload (A's per-step record has no pause over 2 s after
  the start; the status samples show a 15 s plateau that is the heartbeat
  being late while B loaded, not A stopping). I6 passes. A's recording in
  P-c1 began at step 41,765 because A had been stepping while `zebrafish`
  loaded, beyond the alone run's 14,327 steps, so P-c1 has no matched
  blocks; F-c1 below repeats it with a longer alone reference.
- **Remaining leak found by profiling.** In 30 s of P-c1 the global Rayon
  pool used 185 CPU-seconds and the four per-network pools 43 (A's own
  thread 10). The morphology job (`spawn_morpho_evolution_async`) runs on
  its own OS thread, so its parallel sections go to the global pool, which
  every network shares. Per-network pools therefore isolate the step but
  not the morphology work.

**Morphology job inside the network's pool (F runs, tried and reverted).**
A build that spawned the morphology job into the network's own pool was run
as F-a1 (alone, 700 s), F-a2 (alone), F-b1 and F-c1 (cpu-a, same settings).
With A in a one-thread pool, A's seconds-long morphology jobs then run on
A's only thread between steps: A's median step compute alone rose from
6.5-7.9 ms to 0.8-1.4 s, its median rate fell to under 1 step per second,
and its longest pause alone was 12.6 s. It also did not make A
reproducible (F-a1 against F-a2 still diverge at step 4). The change was
removed from this branch. A proper fix needs a separate morphology pool per
network, or cores pinned per network (open item). F-c1 repeated the crash
test with the same outcome as P-c1: B's panic was contained, the worker
kept its PID, B was loaded again after 30 s and stepping after 46 s.

### E1d. Depth control couples networks

With the production depth controller on (target 10 ms per step, shared
pool, cpu-e):

| Network | Configured depth | Alone: lowest / last depth (reductions) | With B, C, D: lowest / last depth (reductions) |
|---|---|---|---|
| `celegans` (A) | 5 | 1 / 3 (14) | 0 / 0 (5) |
| `nao` | 3 | | 0 / 0 (3) |
| `hexapod` | 4 | | 3 / 3 (1) |

The controller lowers depth even for A alone, because single long steps
(morphology, growth) pass the 10 ms target although the mean is near it. With
neighbours, A and `nao` were taken to depth 0: a neighbour's load changed
A's biology. `zebrafish` did not step during this recording. This is the
coupling the capacity policy's depth hold removes (E2).

### E2. Autoscaling (cpu-a, target 50 ms per step)

E2a: one static worker `w1` (4 CPUs) with `nao-1`, `nao-2`, `hexapod-1`,
`hexapod-2`; capacity policy on; Slurm provider; up to 3 nodes; per-network
pools on. E2b: the same with at most one node and 2 modelled FPAA units.

What the policy did in E2a, in order (orchestrator log):

| Time after load | Event |
|---|---|
| 52 s | `scale_out` for `hexapod-1`: no existing node had headroom (1 node, max 3); Slurm job 4977 submitted |
| 76 s | provisioned node `auto-e2a-...-1` joined (about 24 s after the request) |
| next ticks | `migrate` `hexapod-2`, then `hexapod-1`, to the new node; both failed: `Live snapshot RPC timed out` on `w1`; policy logged `error` and resumed each network on `w1` |
| 90 s later | `drain` (no overload, nothing to move) and `scale_in`: job 4977 cancelled |
| 322 s | `scale_out` again (job 4980); node 2 joined at 349 s |
| after node 2 joined | `migrate` `hexapod-1`; `handoff`: 50 MB live state exported from `w1` in 2.1 s |
| end (719 s) | `hexapod-1` still listed on `w1`; the provisioned node held no network; job 4980 still running (released by the harness) |

Final counters: `scale_out` 2, `scale_in` 1, `migrate` 3, `error` 2,
`fpaa` 0, `depth_permit` 0; utilisation ratio 0.43.

E2b (one node allowed): the policy chose `fpaa` for `hexapod-1` and
`hexapod-2` (the modelled pool had 2 free units) and issued no
`depth_permit`.

Against the pass conditions:

- A1, depth not lowered before every other step was tried: **fails.** The
  policy never permitted depth, but the worker's own depth controller still
  lowered it: `hexapod-1` 9 times and `hexapod-2` 13 times in E2a (8 and 4
  in E2b), mostly restored within seconds. The policy's hold reached
  `hexapod-1` only 4 times. The controller reacts to single long steps
  within seconds; the hold is sent only after the policy has seen the
  network over target, so it comes too late and does not cover every
  network.
- A2, a network moves to the new node with its live state: **fails.** Two
  live-snapshot exports timed out (the failure was handled safely: the
  network kept running where it was), and the one export that succeeded
  did not end with the network running on the new node. Not diagnosed.
- A3: not reached, because nothing moved.
- A4, the provisioned node is drained and released: **passes** for the
  first node (released 3 min 14 s after it was requested); the second was
  still held at the end of the run.
- A5, metrics: **passes.** Scale-out, scale-in, migrate, error, FPAA and
  depth-permit counts, overloaded and held networks and utilisation were
  all exported.
- E2b order, FPAA before depth: the policy's order holds (FPAA chosen, no
  depth permit), but depth still fell through the worker's controller, as
  in A1.

The policy's reason text prints `step compute 29.0 ms > target 50.0 ms`
when the trigger was in fact the worker having lowered depth (`depth 3/4`);
the text should name the trigger.

### E3. Scaling (cpu-e, 4 CPUs per worker, shared pool, 3 repeats)

| Configuration | Workers asked / used per run | Networks moved during measurement | Aggregate steps/s, mean [95 % CI] | Per-network steps/s |
|---|---|---|---|---|
| strong, n = 1 (8 networks) | 1 / 1, 1, 1 | 0, 0, 0 | 7.4 [5.3, 9.6] | 0.93 |
| strong, n = 2 | 2 / 1, 2, 2 | 0, 0, 1 | 9.7 [3.3, 16.1] | 1.21 |
| strong, n = 4 | 4 / 3, 2, 2 | 1, 1, 5 | 25.2 [-16.5, 66.8] | 3.14 |
| weak, n = 1 (2 networks) | 1 / 1, 1, 1 | 0, 0, 0 | 21.1 [11.6, 30.6] | 10.5 |
| weak, n = 2 (4 networks) | 2 / 2, 1, 2 | 3, 0, 3 | 17.2 [0.9, 33.5] | 4.3 |

Per run, strong n = 4: 37.1, 32.4 and 6.0 steps/s. In the first two the
networks spread over 3 and 2 workers; in the third, 5 networks moved during
the measurement window and only 2 workers stepped.

- Strong scaling: speedup S(2) = 1.30 [0.36, 2.24], efficiency
  E(2) = 0.65 [0.18, 1.12]; S(4) = 3.38 [-2.3, 9.1], E(4) = 0.84
  [-0.58, 2.27].
- Weak scaling: W(2) = 0.41 [-0.02, 0.84]. The 4-worker weak run was not
  made (the batch ran s1, s2, s4, w1, w2).
- **Verdict: scaling is not established.** When the 8 networks did spread
  over more workers, aggregate throughput rose 4.4 to 5 times over one
  worker (one worker is heavily over-subscribed: 8 networks with morphology
  in one 4-CPU pool, so a super-linear gain is possible). But placement did
  not reliably spread the networks: in 4 of the 9 multi-worker runs at
  least one worker stepped nothing or almost nothing, and networks were
  still moving during the measurement window. The registered bounds
  (E(4) at least 0.7, W(4) at least 0.8) are not shown with confidence.
  The placement-dynamics run (workers joining and leaving with the policy
  on) was not made.

### E4. Large network: BANC (cpu-a, one worker, cap 16 GB)

| Run | Load time | Resident memory, peak / steady | Steps in the 2-minute window | Step compute |
|---|---|---|---|---|
| (a) as deployed | 7.0 min | 12.0 / 9.7 GB | none completed | not reported |
| (b) `NM_REALTIME_IPC=1` | 5.5 min | 10.2 / 7.8 GB | 15 to 330 (2.6 steps/s) | 352 ms (20,048 cells) |

The host kept at least 18 GB available. The worker's own estimate
("~20090 MB steady + ~10383 MB transient") over-states what it used by
about 2 times.

- BANC is hosted inside 16 GB in both modes. As deployed (a), it did not
  finish a step within 2 minutes (the status kept the pre-step snapshot,
  so how long its first step takes is not known). With real-time IPC (b),
  as `nn_tcp_server` runs it, it steps at 2.6 steps/s.
- FAFB was not tried: the registered rule allowed it only if BANC (a)
  stayed under 8 GB, and it used 9.7 GB. Scaled by the BANC ratio, FAFB
  would need about 15-20 GB steady in the distributed worker: more than
  the 16 GB caps on cpu-c, cpu-d and gpu-a; only cpu-a (20/24 GB) could try it,
  with real-time IPC.

**Why the distributed path costs 4-5 times `nn_tcp_server`'s memory.**
Measured: BANC needs 7.8 GB steady in the distributed worker with real-time
IPC and 9.7 GB without, against 1.95 GB in `nn_tcp_server` on gpu-a. From
the code (not measured item by item):

1. `nn_tcp_server` runs with real-time IPC, which turns off growth,
   morphology, metabolism, pruning, weight maintenance and connection
   presence; the deployed distributed worker keeps them, and their state
   is the measured 1.9 GB between (a) and (b).
2. On load the morphology is rebuilt three times (import, topology rebuild
   for the assigned layer range, first step), each with its own transient
   copy.
3. Synapse maps for morphology are dense (n squared per layer pair) rather
   than sparse.
4. glibc keeps per-thread arenas; with 46 Rayon and Tokio threads, freed
   load buffers are not returned (try `MALLOC_ARENA_MAX=2`: registered as
   E4 (c), not run).
5. The worker exports a full snapshot periodically (autosave and handoff
   readiness), holding the serialised copy next to the live network.
6. The load payload is kept as strings while the network is built from it.
7. The IPC owner keeps a second `Runner` for the real-time bridge.
8. A layer shard still holds the whole network, not only its layers.

Items 2, 4, 5 and 6 are transient or allocator effects and explain the
peak (2.3-2.4 GB above steady); 1, 3, 7 and 8 explain the steady gap. Each
needs its own measurement before a fix is chosen; the cheapest to test are
`MALLOC_ARENA_MAX=2` and dropping the load strings after the build.

## Round 2 (10 Dec): fixes and reruns

Round 1 left three gaps: moved networks did not run on added nodes, workers
lowered depth without a permit, and placement neither spread networks over
the workers nor held still while measuring. The engine changes are the
"(Round 2)" rows of the table above. All round-2 timing runs are on cpu-e
(no CI runner); the E2 runs on cpu-a are functional, not timed.

### E2, round 2 (cpu-a, per-network pools, depth held by default)

- **E2a2, target 50 ms:** with depth held, no network went over 50 ms
  (step compute 11-33 ms), so the policy correctly did nothing: no
  scale-out, no permit, and no worker lowered depth (0 reductions,
  10-11 holds for the two hexapods). In round 1 the same run had 9-13
  reductions per network.
- **E2a3, target 10 ms, networks as configured (`distributed`, `sharded`,
  1 shard):** the policy scaled out twice (Slurm jobs joined in under
  30 s), handed `hexapod-1` over (49 MB in 1.2 s, then 5.9 MB in 0.5 s) and
  the orchestrator logged `landed`: it ran on the added node 7.7 s after
  the handoff began and kept stepping (41,098 steps by the end). Depth fell
  only after `depth_permit`, issued once the node limit (3) was reached and
  the modelled FPAA pool had no unit. Two problems showed:
  (a) for networks with a sharded deployment, the hierarchical planner
  also loaded copies of other networks on the added node while the
  originals kept running (`nao-1` stepped on two nodes at once), and the
  source copy of a moved network stayed loaded, paused; (b) 18 further
  handoffs of `hexapod-1` from the first added node failed at export.
  Fixed for (a): after `landed`, the old node is told to unload its copy.
  The duplicate placement by the sharded planner is not fixed: the policy
  is meant for single-target networks, so round 2 runs E2 and E3 with the
  same networks set to `individual` (single target) deployment.
- **E2b3, one node, 1 modelled FPAA unit:** depth stayed held (0
  reductions, 49-71 holds) and no permit was issued, but the policy
  offloaded all four networks to the one unit: the modelled pool did not
  count units in use. Fixed (`free_units` takes the number already
  offloaded; unit test).

- **E2a4, target 10 ms, single-target networks, build with the FPAA fix:**
  the whole order worked on real Slurm nodes.
  - `scale_out` for `nao-1`; the node joined; `nao-2` (25.0 MB) and `nao-1`
    (25.5 MB) were handed over in 1.4 s and 0.9 s and both `landed` on the
    added node (91 s and 107 s after the handoff began: the new worker
    built each network from the 25 MB state).
  - A second `scale_out`; both nao networks moved on to node 2 (4.5-4.7 MB
    live state, 1.2-1.5 s) and `landed` there within 9.3 s and 10.6 s.
  - With 3 nodes (the maximum) and no FPAA unit, `depth_permit` for
    `hexapod-1` and `hexapod-2` only; depth fell only for these two (43 and
    42 reductions); `nao-1` and `nao-2` kept their depth (0 reductions).
  - After the load dropped: `drain` and `scale_in` of node 1 (Slurm job
    released), `drain` of node 2 with its two networks handed over, and
    `scale_in` of node 2. Every network kept running.
  - Defects seen and fixed in the next build: the drain of node 2 chose
    node 1, which had just been released (the landing check then put the
    network back after 180 s: nothing was lost, but it waited); and a
    network still loading on its new node was picked to move again (15
    export failures, each handled by resuming it where it was). Released
    nodes are now excluded as targets (unit test), and a network counts as
    just placed until it lands.
- **E2b4, one node, 1 modelled FPAA unit:** `fpaa` for `nao-2` (the unit),
  then `depth_permit` for `hexapod-2`, `nao-1`, `hexapod-1`; depth fell only
  for those three; `nao-2` kept its depth (0 reductions, 81 holds). The
  order other node, new node, FPAA, depth holds, and depth falls only after
  a permit.
- **Duplicate copies (found in the round-2 E3 runs, fixed).** When a worker
  took minutes to load several networks, the orchestrator placed a network
  again on another worker and the first worker, finishing its load, ran it
  too: the same network stepped on up to three workers at once, so the
  first round-2 E3 runs counted copies and were discarded. Workers now get
  `UnloadNetwork` for any copy of a whole-network placement once the
  assigned node runs it (unit test), and E3 measures only once every
  network runs on exactly one worker.

- **E2a5, target 10 ms, build with all fixes above:** every move landed and
  none failed.
  - `scale_out` for `hexapod-2` (25.9 ms); `hexapod-2`, `nao-1` and `nao-2`
    were handed to the added node (49.3, 25.2 and 25.3 MB in 1.0-2.9 s) and
    `landed` 50-56 s after their handoffs began.
  - A second `scale_out`; the same three moved on to node 2 (5.6-8.3 MB,
    0.2-0.4 s) and `landed` within 7.3-10.3 s.
  - 6 `migrate`, 6 handoffs, 6 `landed`, 0 `error`, 0 export failures
    (E2a3: 18, E2a4: 15). `nao-1` and `nao-2` kept their depth (0
    reductions); depth fell only for the two hexapods after `depth_permit`.
  - Drain and scale-in were not reached: the load did not drop within the
    300 s tail.
  - **The test networks were not single-target.** `hexapod-1` was never
    moved, but the planner split it over `w1` and the first added node
    (480 + 308 neurons). The two parts ran at different step counts (50,167
    and 36,554) and spike forwarding between them timed out at 120 ms, so
    the sharded mode's parts do not run in lock step. The cause is in the
    loader: `migrate_legacy_import` turns an individual-only deployment in
    a network file back into `distributed` + `sharded`, so the `_ind`
    copies used in E2a4, E2a5 and the first round-2 E3 attempt were
    sharded networks. The moved networks were single-target only because
    a move forces it. Single-target placement has to be set in the
    orchestrator's network spec (`"execution_modes": ["individual"]`,
    applied after loading); E2a6 and E3 use that.

- **E2a6, target 10 ms, single-target networks set in the spec:** no
  network was split (0 plans over 2 nodes, against every hot network in
  E2a5).
  - `scale_out` for `nao-2` (10.8 ms); `nao-2` (25.2 MB, 0.8 s) and
    `hexapod-2` (49.3 MB, 3.8 s) handed over and `landed` on the added node
    after 55 s and 51 s.
  - A second `scale_out`; both moved on to node 2 (6.5 and 9.7 MB,
    0.2-0.4 s) and `landed` within 9.3 s and 9.5 s.
  - 4 `migrate`, 4 handoffs, 4 `landed`, 0 `error`, 0 export failures.
    At the end each network ran on exactly one node (`w1`: `nao-1`; node 1:
    `hexapod-1`; node 2: `hexapod-2`, `nao-2`) and kept stepping.
  - Depth fell only after a permit: `nao-1` (alone on `w1` at 14.6 ms, so
    no node could help it; 85 reductions), `hexapod-1` and `hexapod-2` (4
    each). `nao-2` had no permit and kept its depth (0 reductions, 41
    holds).
  - One defect showed: `hexapod-1` had not started stepping on `w1` when
    node 1 joined, so the ordinary planner placed it afresh on node 1. Its
    never-stepped copy on `w1` (step 0) stayed loaded for about 200 s
    before it was unloaded. It lost no state and took no compute. The same
    defect stopped the first single-target E3 attempt: with 8 networks
    building on two 4-CPU workers, the planner placed each still-loading
    network again on every pass, and after 15 minutes `hexapod-1` ran on
    both workers and other networks on neither. Fixed: a single-target
    network that no node reports yet keeps the node it was given for the
    primary load grace (`NM_PRIMARY_LOAD_GRACE_SECS`, default 60 s; E3 uses
    600 s), and goes anywhere once the grace passes or the node leaves (unit
    test).
  - Drain and scale-in were not reached in E2a5 or E2a6 (the load stayed
    near the target); E2a4 showed both.

### E3, round 2 (cpu-e, per-network pools, single-target, placement frozen)

Build 8e1dfc65 (all round-2 fixes, 147 unit tests pass). Every worker is a
Slurm job on cpu-e with 4 CPUs (`NM_NETWORK_THREAD_POOLS=1`, depth control
off). Networks are single-target (set in the spec). Measurement starts only
once every network runs on exactly one worker and every worker runs its
share (N/n); placement is then frozen. cpu-e has 46 CPUs and no CI runner,
but its production worker and a language model ran throughout (load
average 32-42).

Three earlier attempts were discarded before any rates were compared (in
`results/e3b-sharded`, `e3b-loadchurn` and `e3b-unscored`): the networks
were still sharded, loading networks were placed again, and the first
placement put all 8 networks on one worker. The last two are the engine
fixes in the changes table.

| Configuration | Placement (networks per worker) | Moved while measuring | Aggregate steps/s, mean [95 % CI] | Per-network steps/s |
|---|---|---|---|---|
| strong, n = 1 (8 networks) | 8 | 0, 0, 0 | 224.9 [204.0, 245.8] | 28.1 |
| strong, n = 2 | 4/4 in all three | 0, 0, 0 | 448.9 [428.1, 469.7] | 56.1 |
| strong, n = 4 | 2/2/2/2 in all three | 0, 0, 0 | 503.9 [451.1, 556.7] | 63.0 |
| weak, n = 1 (2 networks) | 2 | 0, 0, 0 | 143.3 [126.8, 159.9] | 71.7 |
| weak, n = 2 (4 networks) | 3/1, 2/2, 2/2 | 0, 0, 0 | 231.5 [128.8, 334.3] | 57.9 |
| weak, n = 4 (8 networks) | 2/2/2/2 in all three | 0, 0, 0 | 468.1 [366.7, 569.5] | 58.5 |

Placement balances the count of networks, not their cost: in some runs one
worker held two hexapods (about 20 ms of compute per step each) and
another two naos (about 10 ms). Run `w2-r1` reached the 900 s readiness
limit with 3/1 and was measured anyway; it is kept in the registered
numbers and left out in a sensitivity line below.

- **Strong scaling:** speedup S(2) = 2.00 [1.79, 2.20], E(2) = 1.00
  [0.89, 1.10]; S(4) = 2.24 [1.93, 2.55], **E(4) = 0.56 [0.48, 0.64]**.
  The registered bound E(4) at least 0.7 is **not met**: the whole interval
  is below it.
- **Weak scaling:** W(2) = 0.81 [0.44, 1.18]; **W(4) = 0.82 [0.62, 1.02]**.
  The point estimate meets the registered bound W(4) at least 0.8, but the
  interval reaches 0.62, so it is **not shown with confidence**. Without
  `w2-r1`, W(2) = 0.89 [0.47, 1.31].
- **Why strong scaling stops at about 2 workers (not registered; read from
  the same runs).** Each network runs whole on one worker, so it can use at
  most the CPUs its worker gives it, and its step is mostly serial. Going
  from 1 to 2 workers took each network from about half a CPU to one CPU,
  and its rate doubled (2.00 [1.79, 2.20]). Going to 4 workers gave each
  network 2 CPUs, and its rate rose only 1.12 [0.99, 1.25]. At n = 4 each
  network ran at 0.88 [0.74, 1.02] of its rate in the weak n = 1 runs,
  which have the same load per worker (2 networks on 4 CPUs) on a single
  worker. So the engine's own cost of spreading 8 networks over 4 workers
  is small (0 to 26 %); the limit is that 8 networks of this size cannot
  use 16 CPUs. Strong scaling of a fixed set of whole networks ends at
  about one CPU per network. Beyond that, a network must be split across
  workers, and the sharded mode does not yet run its parts in lock step
  (E2a5).
- **Verdict.** Adding workers adds throughput. Aggregate steps/s rose from
  225 to 449 to 504 for the same 8 networks, and from 143 to 232 to 468
  when the networks grew with the workers. Scaling was linear to 2 workers
  (E(2) = 1.00). The registered n = 4 bound fails for strong scaling, and
  weak scaling meets its bound only as a point estimate. A fully
  distributed engine with many networks scales by networks, up to about
  one CPU per network; it is not shown to scale beyond that.

**Placement dynamics (join and leave).** All 8 networks start on `w1` with
the policy on (no provider, so it can only move networks). `w2`, `w3` and
`w4` join at 90, 180 and 270 s, and `w4` is cancelled at 480 s.

- `join-r1`, target 40 ms: no network went over 40 ms (step compute at
  most about 27 ms), so the policy correctly moved nothing. The run tested
  nothing.
- `join-r2`, target 15 ms, sustain 100 s:
  - Before `w2` joined, 3-4 hexapods were over target and no node existed,
    so the policy issued `depth_permit` for them. No depth was lowered
    before they moved (0 reductions; every network kept full depth).
  - `w2` joined at 90 s. All four hexapods moved to it at 95.7, 99.4,
    102.7 and 108.1 s (6-18 s after the join; 49-51 MB handoffs in
    2.6-4.0 s, each `landed` 10-12 s after it began). After that no
    network was over target.
  - `w3` (180 s) and `w4` (270 s) joined while no network was over target,
    so nothing moved. That is correct, but it means the registered "a move
    within 120 s of each join" holds only for `w2`.
  - At 697 s `nao-4` went over target and moved to `w3` within 4 s.
  - `w4` left at 480 s with no network on it, so re-placement after a
    leave was not exercised. Every network kept stepping.
  - 5 `migrate`, 5 `landed`, 0 `error`. Final placement: `w1` 3, `w2` 4,
    `w3` 1.

## Limits and what was not proven

- **No bit-identity.** One network alone is not reproducible step for step
  (hidden activity diverges by step 4 even with a one-thread pool), so
  isolation is shown statistically, within the 3 % by which two alone runs
  already differ, not bit for bit. The source of the divergence is open.
- **Few matched blocks.** Because A started stepping before recording, the
  co-resident runs share only 3 to 8 blocks (300 to 800 steps) with the
  alone run in the shared-pool runs. The intervals are honest but wide.
- **One step-time limit is at the edge even alone.** A's 95th percentile
  step compute alone is 9.8-10.1 ms on cpu-a and 24-35 ms on the busier
  cpu-e, against the 10 ms target, because of A's own occasional morphology
  and growth steps. Co-resident it is 16-18 ms with per-network pools.
- **cpu-a also runs the organisation's ARM64 GitHub Actions runner**
  (outside Slurm). Its journal shows a `Package Linux (ubuntu25.04 arm64)`
  job from 21:54 to 00:27 UTC and `Verify (ARM64)` jobs from 00:28 on
  9-10 Dec. Every round-1 cpu-a run overlapped one of them: E1 pooled
  (P-a1 to P-c1, 23:02-23:30), E2a and E2b (23:30-23:53), E4 (23:53-00:10)
  and the F runs (00:10-00:48). The alone and co-resident E1 runs share the
  same background job, so the comparisons between them stand, but absolute
  rates and step times on cpu-a (including A's 0.6 rate ratio) may be lower
  than on a quiet host. cpu-e has no runner; round-1 E1 (shared pool), E1d
  and E3 ran there. Round 2 runs every timing measurement on cpu-e.
- **Hosts were shared with production.** cpu-a and cpu-e ran their production
  workers and a language model during every run. Timings vary with that
  load; the comparisons are within runs made close together.
- **`NM_DISTRIBUTED_AUTOSTART=0` is not honoured** for networks loaded
  through the orchestrator; networks start when loaded. Not fixed here.
- **One unexplained sensory mismatch** (one step of 759 in E1c-1, shared
  pool). A's input is a function of its own step only, so this is either a
  recording race at a step boundary or a real leak; it did not recur in
  E1c-2 or in the pooled runs.
- **The FPAA pool was modelled** (a count of free units), not exercised on
  hardware. The policy's order (other node, new node, FPAA, depth) is shown;
  an actual FPAA offload of a network's kernel is not.
- **Round-1 E3 is superseded.** It used the shared pool and, as round 2
  found, the networks were sharded and the first placement put every
  network on one worker; its numbers are kept above only as history.
- **Round-2 E3 ran on one host.** All workers were Slurm jobs on cpu-e
  (4 CPUs each, 16 of 46), beside its production worker and a language
  model. Workers on separate hosts add network latency that these runs do
  not include, but the networks did not exchange spikes, so it matters
  only for control traffic.
- **Placement balances counts, not cost.** One worker could hold two
  hexapods and another two naos. A cost-weighted placement (by step
  compute) would even out per-worker load.
- **Strong scaling past one CPU per network is not available.** A whole
  network's step uses about one CPU. Splitting a network across workers
  (sharded mode) runs its parts at different step counts, with spike
  forwarding timeouts (E2a5), so it is not a sound way to scale one
  network yet.
- **Network files cannot ask for single-target placement**: loading turns
  an individual-only deployment into `distributed` + `sharded`. The startup
  spec (`execution_modes`) works and now reaches placement.
- **Scale-out stayed on the test hosts.** The Slurm provider added workers
  on cpu-a; NMC as the production provider is specified (below) but not
  built.
- **Morphology still runs in the global pool, and per-network pools are
  not pinned to cores.** Moving morphology into a one-thread network pool
  made that network about 100 times slower (F runs), so it was reverted.
  Pinning was not done in round 2: per-network pools have as many threads
  as the worker has CPUs, so pinning them would need a core-set planner
  rather than `core_affinity` calls.
- **FAFB not tried**, and BANC as deployed did not complete a step within
  2 minutes.
- **The heartbeat reports a stale status for a network in a long step**
  (it falls back to the last cached snapshot while the step holds the
  network's lock); `zebrafish` showed "0 steps, not playing" for minutes
  while computing.

**Next steps** (after round 2), in order: (1) cost-weighted single-target
placement, then repeat weak scaling at n = 4 and 8 across hosts (cpu-e,
cpu-f, gpu-b); (2) lock-step sharding, so one network can use more than one
worker, which is the only way past E(4) for a fixed set of networks;
(3) a per-network morphology pool or per-network core sets, then re-run
E1b for I5; (4) BANC (a) first-step time, `MALLOC_ARENA_MAX=2`, then FAFB
on cpu-a. Round 1's steps (handoff, depth hold, placement quorum and
freeze) are done.

## Production rollout proposal

Nothing here is deployed. Before step 4 (policy acting for real), the E2
failures must be fixed: networks must move onto added nodes, and depth must
be held by default while the policy is on. Steps 1 to 3 are safe now.
Order, with a way back at each step:

1. **Merge this branch** after review. Behaviour that changes without any
   setting:
   - a panicking network no longer exits the node; only that network is
     unloaded and placed again (`NM_EXIT_ON_NETWORK_PANIC=1` restores the
     exit);
   - new single-target networks are spread over nodes instead of piling on
     the best one; networks already running keep their node;
   - a preload-only (large) network is no longer sent as a bare
     configuration to a node that did not preload it;
   - heartbeats carry per-network compute, steps and depth (additive).
   Everything else is off by default.
2. **Per-network pools on one host first.** Set `NM_NETWORK_THREAD_POOLS=1`
   in `/etc/default/aarnn-node` on one worker (swarmhpc
   `aarnn_native` role variable), watch the shared brain's step rate and the
   host CPU for a day, then roll to every worker. Way back: unset it.
3. **Policy in dry run.** On the orchestrator (swarmhpc k8s manifest for
   the AARNN orchestrator pod): `NM_AUTOSCALE=1`,
   `NM_AUTOSCALE_DRY_RUN=1`, `NM_AUTOSCALE_TARGET_STEP_MS=18` (the production
   depth target), `NM_AUTOSCALE_METRICS_ADDR=0.0.0.0:9466` with
   `NM_AUTOSCALE_METRICS_TOKEN_FILE`, plus a Service
   port and the Prometheus scrape job and alert rules from the next section.
   Read the `proposed_*` events for a week.
4. **Policy live, existing nodes only.** Drop the dry run, keep
   `NM_AUTOSCALE_MAX_NODES` at the current worker count and no provider: the
   policy moves networks between the existing workers and holds depth
   while it does; depth is permitted only when no worker has room.
5. **Provider.** Until NMC serves `/aarnn/capacity/requests`, a command
   provider can start an extra worker instance through Slurm on the cpu-x
   hosts (the scripts in `scripts/qa/multinet/` show the shape; production
   needs a `aarnn-node@.service` template unit so a second instance runs
   under the same `aarnn` user and under the host's AARNN memory budget).
   Then switch to `NM_AUTOSCALE_PROVIDER=http` with NMC.
6. **swarmhpc changes, in one PR:** the orchestrator env and Service port,
   the `aarnn-node@.service` template and an `aarnn.slice` carrying the #345
   per-host memory caps for all AARNN instances on a host (so an extra
   instance shares, not adds to, the cap), the scrape job and the alert
   rules.

## NMC and Tracey integration

Nothing in NMC or Tracey was changed for this work. This section is the
contract the orchestrator now offers and what each of them has to add.

### What the orchestrator offers

- **Capacity requests** (`NM_AUTOSCALE_PROVIDER=http`,
  `NM_AUTOSCALE_HTTP_URL=<NMC base>`, bearer token from
  `NM_AUTOSCALE_HTTP_TOKEN_FILE`):
  - `POST {base}/aarnn/capacity/requests` with JSON
    `{"request_id", "node_id", "brain_id", "orchestrator", "network_id",
    "reason", "min_memory_bytes"}`. The orchestrator expects
    `{"ticket": "...", "node_id": "..."}` back (2xx). `node_id` is the id the
    new worker must join with (`--node-id`); `min_memory_bytes` is the memory
    the new node must offer under its cap (the network's share of its current
    node's resident memory plus `NM_AUTOSCALE_MIN_FREE_MEMORY_MB`).
  - `DELETE {base}/aarnn/capacity/requests/{ticket}` when the policy has
    drained the node and wants it released (2xx or 404 count as done).
  - A request that has not produced a joined node within
    `NM_AUTOSCALE_PENDING_TIMEOUT_S` is dropped and logged as an error; the
    policy asks again after the cool-down.
- **Metrics** (`NM_AUTOSCALE_METRICS_ADDR`, Prometheus text at `/metrics`):
  `aarnn_autoscale_enabled{provider}`, `aarnn_autoscale_nodes{state}` (joined,
  pending, provisioned, draining), `aarnn_autoscale_node_limits{bound}`,
  `aarnn_autoscale_utilisation_ratio` (mean of step compute over target),
  `aarnn_autoscale_target_step_ms`, `aarnn_autoscale_overloaded_networks`,
  `aarnn_autoscale_depth_hold_networks`, `aarnn_autoscale_actions_total{action}`
  (`scale_out`, `scale_in`, `migrate`, `fpaa`, `depth_permit`, `drain`,
  `error`),
  `aarnn_network_step_compute_ms{network}`,
  `aarnn_network_aarnn_depth{network,kind}` (current, desired),
  `aarnn_node_networks{node}`, `aarnn_node_host_cpu_percent{node}`,
  `aarnn_node_memory_headroom_bytes{node}`.
  Per network and hosting node, so that a brain going quiet shows:
  `aarnn_network_spikes_per_second`, `aarnn_network_input_events_per_second`
  (both over the last step-watch window), `aarnn_network_dopamine_level`,
  `aarnn_network_serotonin_level`, `aarnn_network_noradrenaline_level`, all
  with `{network,node}`.
  The endpoint runs on the orchestrator whenever the address is set, with the
  policy on or off. On an address that is not loopback it needs
  `NM_AUTOSCALE_METRICS_TOKEN_FILE`, a file with a bearer token: without it
  the endpoint does not start (one log line says why) and the orchestrator
  runs on. Prometheus sends the token with
  `authorization: { credentials_file: ... }`; other callers get 401. The file
  is read for each request, so the token can be replaced without a restart.
  `network` is the id of a network the orchestrator starts with. Any other
  network may carry a name its customer typed, so its label is
  `sha256-<first 12 hex digits of the id's SHA-256>`:
  `printf %s "$ID" | sha256sum | cut -c1-12`.
- **Events**: every decision is one log line
  `[autoscale] action=<kind> network=<id> node=<id> reason=<text>` and is
  kept (last 64) in `GetSystemStatus.autoscale.events`.

### NMC (repo `nmc`, `nmc_server`)

1. Serve `POST /aarnn/capacity/requests` and
   `DELETE /aarnn/capacity/requests/<ticket>` (same style as the existing
   `/aarnn/inventory`, `/aarnn/runtime/resources` and
   `/providers/compute/jobs/<id>` routes; no `/api` prefix). On a request it
   picks a host in the compute order (cpu-x, then gpu-x, then llm-host, then
   pi-x; never ctl-host), skipping any host whose `aarnn-node` cap
   (swarmhpc #345) or current headroom (`/aarnn/runtime/resources`) is below
   `min_memory_bytes`, and starts a worker there with the given `node_id`
   and orchestrator address. Starting can reuse `/node/recruit` (SSH
   bootstrap) for hosts without a native node, or start a second
   `aarnn-node@<node_id>` instance where one already runs. It returns the
   ticket at once and does the start as an async job, like
   `/providers/compute/jobs/<id>`.
2. Release on `DELETE`: stop that worker instance, not the host's main
   node.
3. Keep its own view: if a host becomes unreachable, NMC's existing IPMI
   recovery applies; a ticket whose node is gone is reported as released.
4. Optional: when the orchestrator's `aarnn_autoscale_utilisation_ratio`
   stays well under the headroom fraction for long, NMC may itself propose
   consolidation (it already has the estate view); the orchestrator's own
   scale-in only ever releases nodes it provisioned.

### Tracey and the estate alerts (repos `tracey`, `swarmhpc`)

1. swarmhpc, `prometheus-stack.yaml.j2`: add a scrape job
   `aarnn_autoscale` for the orchestrator's metrics address (new variable
   `prometheus_aarnn_autoscale_targets`, defaulting to the orchestrator
   service on port 9466 inside the cluster).
2. swarmhpc, `prometheus-estate-alert-rules.yml.j2` (next to the #346
   memory rules):
   - `AarnnNetworkShortOfCompute` (warning):
     `aarnn_autoscale_overloaded_networks > 0` for 10 min, i.e. the policy
     could not cure an overload in that time.
   - `AarnnDepthPermitted` (warning): `increase(aarnn_autoscale_actions_total{action="depth_permit"}[15m]) > 0`;
     a network's biology is being reduced because no node, new node or FPAA
     unit was available. This is the signal to add hardware.
   - `AarnnCapacityRequestsFailing` (warning): `increase(aarnn_autoscale_actions_total{action="error"}[30m]) > 2`
     (a provider call failed or a requested node never joined).
   - `AarnnClusterUnderused` (info): `aarnn_autoscale_utilisation_ratio < 0.2`
     and `aarnn_autoscale_nodes{state="joined"} > 1` for 1 h.
   - `AarnnNodeMemoryLow` (warning): `aarnn_node_memory_headroom_bytes < 1e9`
     for 10 min (complements the host-level #346 rules with the per-node
     cgroup view).
3. Tracey: read the same metrics (or the `[autoscale]` log lines through its
   existing collectors) and score over- and under-use per host next to its
   host telemetry. The orchestrator already folds Tracey host telemetry into
   node memory pressure (`telemetry_source = "tracey"`), so Tracey's host
   view and the policy's node view agree. Tracey does not act on capacity
   itself; its findings reach the operators through the alerts above and
   NMC through its existing fleet feed.
