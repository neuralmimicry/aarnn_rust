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

All networks are the production snapshots from sm00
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
and a test brain id. Workers are Slurm jobs on qc00 and qc04 with a CPU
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

Runs (one worker W1, 8 CPUs, on qc00, plus the orchestrator):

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
(qc04 first, then qc00) and returns the Slurm job id as the ticket;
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

BANC on one worker on qc00, memory-capped at 16 GB, three ways:
(a) the distributed worker as deployed (it preloads the file; the
orchestrator holds only the configuration, because the snapshot is over
256 MiB); (b) as (a) with `NM_REALTIME_IPC=1`, which turns morphology off as
`nn_tcp_server` runs it; (c) as (b) with `MALLOC_ARENA_MAX=2`. Measures:
peak and steady resident memory, load time, step time. Pass: BANC is hosted
and steps within 16 GB in (a). FAFB is tried only if BANC (a) stays under
8 GB, since FAFB needed twice BANC's memory in `nn_tcp_server` (3.9 GB
against 1.95 GB on sm00); otherwise the blocker is stated with the fix.

## Changes to the engine

(after the runs)

## Setup

(after the runs)

## Results

(after the runs)

## Limits and what was not proven

(after the runs)

## Production rollout proposal

(after the runs)

## NMC and Tracey integration

(after the runs)
