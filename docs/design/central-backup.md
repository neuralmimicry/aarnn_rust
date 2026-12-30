# Central backup of running networks (D7)

Status: design and phase plan. Phase 0 (the interim fetch tool) and phase 1
(per-owner backups with per-layer restore, section 8) are implemented on this
branch. The block format, loader and streaming load that later phases build
on are specified in `docs/design/streaming-shard-load.md` (sections 2, 3 and
5; PR #122). This document states what the central backup must guarantee,
how it does so at any network size, and in which order it is built.

## 1. Why: what production does today (11 Dec 2026)

- The shared brain's canonical `latest.snapshot.json` on the cpu-b PVC is
  written by the web UI's **local** `RunnerEngine`. That engine steps its own
  copy of the network and receives none of the cluster's NAO or Gail input.
- The orchestrator restores from that file when it starts (9 Dec 07:22) and
  holds the result as the `LoadNetwork` payload (647,352,581 bytes). Nothing
  replaces the held payload afterwards (`network_snapshots` is written only
  at startup, on `New`, and by the config merge derived from it).
- Workers keep no state of their own: no `--network`, no
  `NM_RUNTIME_WORKSPACE_BINDINGS`, no `NM_DURABLE_SHARD_ROOT`. A restarted
  owner (gpu-a 10 Dec 23:31, cpu-c 23:43, cpu-a 11 Dec 08:42) fetched the same
  647,352,581-byte held payload, so it lost everything its layers learned
  since 9 Dec 07:22. An orchestrator restart does the same for every layer.
- `drosophila_banc_0` and `tenant-aarnn` have no central backup at all.

## 2. Requirements (owner directives D7 and D9, 11 Dec 2026)

1. **Periodic, central, from the owners.** Every running network is backed up
   periodically from its active owners' live state at a consistent cut. A
   restart (owner, orchestrator, whole cluster) restores from the latest
   complete cut. A backup is never taken from a stale copy.
2. **No node holds the whole network to save it**, neither an owner, a store
   node nor the orchestrator. Every component's memory is bounded by its own
   shard plus a fixed window, independent of network size. Saving must work
   for an 86-billion-neuron network spread across many nodes.
3. **Owners never clone a shard to save it.** They encode blocks directly from
   the live runner through a bounded window; the pause is bounded by the
   window, not by the shard's size. `Runner::snapshot()` plus JSON is
   acceptable only as an interim tool at today's sizes (phases 0 and 1).
4. **Logically central, physically sharded.** One catalog (cluster manifest)
   per network and cut; the blocks go to one or more store nodes chosen by
   capacity. Today that is cpu-b alone, and the interfaces allow many.
5. **Incremental.** Only blocks whose content changed since the last published
   cut are written; backup cost scales with change, not size.
6. **Node-independent.** Backups are addressed by network, cut, row group and
   block (with stable neuron IDs), never by node; a node id is provenance
   only. Restore re-plans placement onto the nodes available at restore time
   and may split a saved shard across several nodes or merge several onto one,
   with results identical to the saved state (bit-identical where
   deterministic). A restarted owner's shard may come back on another node.
7. **Store failures lose nothing.** Blocks are replicated (later erasure-coded)
   across store nodes; losing or draining one store node loses no backup, and
   restore reads from whichever store nodes are available.
8. **Restore is the reverse streaming load**, per shard. A whole-network
   single file is optional, derived and streamed; backup and restore never
   need it.

## 3. Design

### 3.1 Units and addresses

- **Block**: a run of one row group's data of one kind (`W_CSR`, `PRESENCE`,
  `CELL`, `TOPO`, `MORPH_CELL`, `MORPH_SYN`, `CHANNEL`, `SKELETON`; format in
  streaming-shard-load §3.3), at most about 1 MiB, encoded canonically so its
  SHA-256 is a content address: `block_id = sha256(bytes)`.
- **Row group**: G consecutive cells of one population, identified by
  `(network, population, first stable neuron id)`. Stable IDs
  (`biological_neuron_ids`, spec 13.1) are stored in the `CELL` block, so a row
  group keeps its identity when cells are added or removed elsewhere.
- **Shard manifest**: the list of `(row group, kind, part) -> block_id, len`
  for one shard at one cut, plus the shard's cut evidence and state digest.
  It is itself stored as blocks (a manifest larger than one block is split).
- **Cluster manifest (the catalog)**: per network and cut, a fan-out tree
  (Merkle) whose leaves are shard manifests, with the cut tag, generation
  numbers, `complete` flag and the root digest. Its root is a few hundred KB
  and the only thing the orchestrator keeps.
- Nothing above names a node. Each manifest entry may carry provenance (which
  owner encoded it), which no reader depends on.

### 3.2 Cut and capture (owner side)

1. The orchestrator opens cut epoch E at tick T with the existing
   consistent-cut machinery (`cut_epoch`, `ParticipantReport`,
   `ChannelMarker`, `NM_CONSISTENT_CUT_ROOT`).
2. At the end of step T each owner captures the **small, per-step state** of
   its shard into the window: per-cell blocks (`CELL`), the channel state and
   its skeleton contribution. Per-cell state is about 0.25 KB per neuron,
   which is 0.2-1 % of a shard at 2-7 thousand synapses per neuron.
3. **Synapse-level blocks** (`W_CSR`, `PRESENCE`, `MORPH_SYN`) are not copied.
   Each row group of the shard is marked *pending* for epoch E. The step loop
   resumes. Before a step mutates a pending row group's synapse data
   (plasticity, growth, pruning), it first encodes that row group's blocks into
   the window (copy-on-write at row-group granularity) and clears the mark.
   A background encoder walks the remaining pending row groups in order,
   encoding them straight from the live runner.
4. **Back-pressure** bounds memory: when the window is full, a step that needs
   to encode a pending row group waits for the sink to drain. The worst-case
   pause is therefore the time to drain one window, not the shard's encode
   time. AARNN plasticity is spike-driven and firing is sparse, so a step
   touches a small share of row groups and the window rarely fills.
5. **Incremental**: the owner keeps, per row group and kind, the hash of the
   block it last published (32 bytes per block of about 1 MiB) and a dirty bit
   set by every mutation since the last cut. Clean blocks are not re-encoded;
   dirty blocks whose new hash equals a stored block are not re-sent.
6. Encoded blocks go to the owner's **sinks**: the store nodes chosen for the
   block (3.3), optionally local disk (fast local restart) and the shard's
   warm replica (refresh, M1). One encode feeds all sinks.
7. When all its blocks are acknowledged by the required number of stores,
   the owner returns its shard manifest's root and cut evidence to the
   orchestrator.
8. The orchestrator publishes the cluster manifest for cut E atomically once
   every shard has reported. A cut with a missing shard is never published as
   complete. The previous complete cut stays the restore point.

Prerequisites in the runner: per-row-group dirty tracking at every mutation
site, and per-row-group block encoders and decoders that read and write the
runner's storage in place (no `Snapshot` struct). Until those exist, phase 2
(below) captures with a step pause instead of copy-on-write.

### 3.3 Store

- A **store node** runs a block service: `PutBlocks` (streamed, verified by
  SHA-256 per block, idempotent: an existing block id is acknowledged without
  writing), `HasBlocks` (batched existence check for incremental writes) and
  `GetBlocks` (streamed reads). Blocks are files or packed segments under
  `NM_BLOCK_STORE_ROOT`, written by temp file plus rename and flushed.
- **Placement of a block** is rendezvous hashing over the live store nodes,
  weighted by free capacity: the top `r` nodes for `block_id` hold it
  (`r = NM_BLOCK_REPLICAS`, default 2 once there are two store nodes, 1 with
  cpu-b alone). Joining or draining a store node moves only about `1/n` of the
  blocks. A repair task re-replicates blocks whose holders fell below `r`.
  Erasure coding (for example 10+4) replaces replication when the store grows.
- **Retention**: blocks are reference-counted by the manifests that name them.
  The store keeps the latest complete cut, a rolling set of older ones
  (`NM_BACKUP_KEEP_CUTS`) and any cut pinned by an operator; unreferenced
  blocks are collected only under storage pressure.
- The existing 6-hourly offline copy in `/srv/aarnn-offline-backups` becomes
  "pin a cut and copy its blocks", or a derived single-file export (3.6).

### 3.4 Restore

- **Which cut**: the latest complete cluster manifest for the network.
- **Where**: the placement planner (streaming-shard-load §4) re-plans from the
  manifest's row-group sizes against the nodes available now (capacity,
  memory budget, latency, placement order). The saved shard boundaries are an
  input, not a constraint: any partition aligned to row groups is valid, so a
  saved shard can be split or several merged.
- **How**: each receiver pulls the blocks of its assigned row groups (plus
  halo and the skeleton) from whichever replica is reachable, through the
  streaming load (§2 of the load design), and builds its runner in place.
  Its memory is its new shard plus the load window.
- **An owner restart** is a restore of that owner's assignment: the planner
  may give it back to the same node or to another; the node that comes back
  later gets whatever the planner assigns. The held `LoadNetwork` payload is no
  longer the source.
- **Advancing the restore point must not reload running workers.** Today the
  orchestrator derives each worker's expected load fingerprint from the held
  payload's bytes and reloads any worker whose reported fingerprint differs
  (`assignment_ready` in the rebalance pass). Simply replacing the held
  payload with a newer backup would therefore reload every worker, owners
  included. Phase 1 separates the two (section 8.3): the orchestrator
  records the load it issued to each worker and expects that load's
  fingerprint; the restore source is consulted only when a worker loads an
  assignment it does not already run.
- **An orchestrator restart** reads the latest complete cluster manifest root
  from the store (a small pointer file, rewritten by rename on publication) and
  restores from it. It never reads blocks.
- **Bit-identity**: a restore with the same partition shape is bit-identical.
  A re-partitioned restore is bit-identical once growth and placement draw from
  per-row-group random streams (plan M4 item 2); until then a re-partitioned
  restore continues correctly but not bit-for-bit.

### 3.5 The web UI and single-node workspaces

- A workspace bound to a cluster network stops stepping its own copy
  (implemented in phase 1, section 8.6). The
  runtime already reloads a workspace when another writer replaces its files
  (`refresh_from_disk_blocking`) and adopts the manifest's `desired_running`.
  For a cluster-bound workspace the web UI becomes a viewer: display
  projections come from the cluster (`GetDisplayProjection`), downloads from
  the assembler (3.6).
- Single-node workspaces (not run by the cluster) keep their JSON autosave.

### 3.6 Whole-network export (optional, derived)

The streaming assembler (load design §5.3) produces legacy JSON from a cluster
manifest by pulling blocks one at a time, for downloads, downgrades and the
offline archive. Neither backup nor restore depends on it.

## 4. Scaling argument (86 × 10⁹ neurons)

Assumptions (state per element as AARNN stores it, sparse storage after M2):

| Element | Bytes |
|---|---|
| synapse: weight f64 + column u32 + presence u32 | 16 |
| synapse morphology record (when morphology is on) | about 48 |
| neuron: per-cell dynamic state | about 250 |
| neuron: topology node + morphology (soma, axon and dendrite segments) | about 1,000-8,000 |

Whole network, with 2,000-7,000 synapses per neuron:

- synapses: 1.7-6.0 × 10¹⁴, so 2.8-9.6 PB without synapse morphology and
  11-39 PB with it;
- neurons: 0.1-0.7 PB;
- total about **3-40 PB**. No single machine can hold it, so the design must
  never need one to.

Per component (each bound is independent of the network's size N):

| Component | Memory bound | Example |
|---|---|---|
| Owner | shard R + window W. W = per-cell state of the shard (about 1 % of R) + copy-on-write budget (64 MiB) + one encode buffer per sink (16 MiB each). | Pi 5 with a 12 GB budget: R ≤ 11.8 GB, W ≈ 0.2 GB. At 16 B per synapse and 2,000 per neuron that is about 3.7 × 10⁵ neurons per node, so 86 × 10⁹ neurons need about 2.3 × 10⁵ such nodes (or about 3,000-40,000 nodes with 1 TB each). The per-node backup cost does not change with the node count. |
| Store node | ingest window (16 streams × 16 MiB = 256 MiB) + block index cache (bounded, for example 1 GiB); the index itself lives on disk | 100 TB per store node: about 10⁸ blocks, an on-disk index of about 5 GB. With replication 2, 3-40 PB needs 60-800 store nodes; with 10+4 erasure coding, 42-560. |
| Orchestrator | cluster manifest root and the tree path being updated: fan-out 4,096 × 64 B per level | About 3 × 10⁹-4 × 10¹⁰ blocks at about 1 MiB; shard manifests of about 12,000 blocks each (1.2 MB); 2.3 × 10⁵ shards fit a three-level tree. The orchestrator holds about 1 MB. |
| Restore receiver | its new shard + load window (16 MiB) + one decode block (4 MiB) | the same as the owner bound |

Time:

- A cut writes only changed blocks. A step touches the row groups of cells
  that spiked (plasticity), plus growth and pruning, so the bytes per cut grow
  with activity and the cut interval, not with N. In the worst case (every
  block changed), one cut costs each owner R / sink rate in background
  bandwidth: 12 GB at 117 MB/s (1 GbE) is about 100 s of transfer, but the
  owner's pause stays at one window drain (64 MiB / 117 MB/s ≈ 0.6 s at most).
- Store ingest scales with the number of store nodes; the owners spread their
  blocks over all of them by the rendezvous hash.
- The orchestrator's work per cut is O(shards × log(fan-out)), a few hundred
  thousand small messages at 86 × 10⁹ neurons. The cut's publication can
  itself be sharded per partition group later.

## 5. Phases (each a PR)

0. **Interim tool (this branch).**
   - `aarnn_rust --fetch-network-snapshot <ADDR> <NETWORK> <OUT>` streams one
     node's live snapshot to a new file: constant client memory (one 1 MiB
     frame), size and SHA-256 checked, atomic rename, `<OUT>.meta.json`
     beside it, `cut_epoch` 0.
   - The node side is today's `snapshot()` copy plus JSON (stepping waits for
     the copy only). It is acceptable at today's sizes only, and it is not
     the D7 mechanism.
1. **Per-owner backups and per-layer restore (this branch, section 8).**
   One compact JSON file per owner and backup, a per-network catalog of the
   layers each file is authoritative for, restore of each layer from its
   newest authoritative backup on owner, orchestrator and whole-cluster
   restarts, warm copies refreshed from the backups, the stale alert, and the
   web UI no longer stepping or saving cluster networks. It still uses
   `Runner::snapshot()` plus JSON (stepping waits for the copy only) and one
   whole runner per file, so it is bounded by today's sizes, not by
   requirement 2.
2. **Block format and store (single store node).**
   - The container and block codecs of load design §3, with an encoder over a
     paused runner. This phase pauses for the whole encode: no copy, no JSON.
   - The block service on cpu-b, the cluster manifest and its publication;
     the phase 1 catalog becomes the cluster manifest.
3. **Incremental checkpoints**: dirty tracking, `HasBlocks` and
   reference-counted retention. Phase 1's files gained incremental backups
   first (29 Dec 2026, section 8.12): a delta of the serialised snapshot
   against the line's full backup, so the store writes under a quarter of
   what it did, with no change on the owners.
4. **Copy-on-write cut** (3.2 steps 2-4), so the pause is bounded by the
   window.
5. **Placement-aware restore**: re-plan onto the available nodes and
   re-partition by row groups, assembling one runner from several owners'
   layers (needs M4's row-group shards and per-row-group random streams for
   bit-identity).
6. **Replicated store**: rendezvous placement over several store nodes,
   repair, then erasure coding.

## 6. Tests

- Round trip: a cut restored onto the same partition is bit-identical to the
  saved runners (growth, morphology, plasticity and neuromodulation on).
- Restore onto fewer nodes, more nodes, and a node set disjoint from the one
  saved; the result matches the saved state (bit-identical once phase 5's
  random streams exist).
- Kill a store node holding blocks: the restore still completes from replicas,
  and repair restores the replica count.
- Drain an owner mid-run: its shard continues elsewhere from the latest cut.
- An incomplete cut (one shard missing) is never restored; the previous
  complete cut is.
- Memory: an owner's peak during a cut stays within R + W; a store node's and
  the orchestrator's stay within their bounds, measured on a network many
  times larger than any single node's budget (assembled from shards that are
  never loaded together).
- Incremental: a second cut with no change writes no blocks.

## 7. Rolling upgrade

- All proto changes are additive (new services `ShardStateTransfer` and a
  block service; new optional fields). Old workers keep the legacy load path
  and are never sent new command types; a network with an old host stays on
  the legacy path.
- The JSON restore file remains readable by old releases until phase 2 is
  deployed everywhere; the assembler can always derive it.

## 8. Phase 1 as implemented (per-owner backups)

Phase 1 meets the D7 and D9 directives of 11 Dec at today's sizes with
whole-runner JSON files, one per owner. The block format (phase 2 onward)
replaces the file format and the capture, not the rules below.

### 8.1 Store and catalog

- One switch: `NM_OWNER_BACKUP_DIR` on the orchestrator (today a directory on
  the cpu-b PVC). Unset, nothing changes.
- Per network `<dir>/<network>/`:
  - `b<seq>-l<layers>.snapshot.json`: one owner's runner, compact JSON,
    written by temp file plus rename, with its size and SHA-256 recorded.
  - `b<seq>-l<layers>.snapshot.delta`: an incremental backup, the same
    snapshot as a delta of a full file of its line (8.12).
  - `catalog.json`: one entry per file with the execution layers it is
    **authoritative** for (the layers its owner actively ran), step,
    simulated time, write and confirm times, bytes, SHA-256, the load
    fingerprint seed, the source node (provenance only) and an `invalid`
    flag.
  - `load-sources.json`: the load the orchestrator last issued to each node
    (8.3).
- A layer's **restore point** is the newest valid entry naming it. Entries
  from before an operator replacement (`New`, a config update or an API
  replace of the payload) are never restore points.
- Retention: each layer's restore point, `NM_OWNER_BACKUP_GENERATIONS`
  (default 2) older generations per layer group, and every file a node's
  issued or queued load still references.

### 8.2 Backups

- One backup at a time per orchestrator, scheduled per (network, owner)
  and most overdue first, every `NM_OWNER_BACKUP_SECS` (default 900, minimum
  60). After a restart the cadence continues from the newest backup's age.
- The owner exports its live runner through `StreamNetworkSnapshot` with
  `compact_json`. On the worker, stepping waits only for the copy under the
  read lock, serialisation runs outside it, and one export runs at a time
  per node (the existing export gate). The orchestrator streams the frames
  to the file, computing SHA-256 and the load seed on the way, and bounds an
  export by `NM_OWNER_BACKUP_TIMEOUT_SECS` (default 1800).
- An owner is exported only while it runs the load issued to it, with those
  layers active: a node that is reloading or changing placement is skipped,
  so a backup never comes from a stale copy.
- A paused network is not exported again: its last backup is confirmed.

### 8.3 Restore source decoupled from the running workers

The orchestrator records the load it issues to each node (assignment, payload
source, fingerprint) and expects that load's fingerprint back. A new backup
therefore never reloads a healthy worker. Per node and network:

| Situation | Load |
|---|---|
| Reports the issued load for its current assignment | none |
| The same load is queued | none (wait) |
| Healthy owner whose placement changed | the same bytes again (placement-only change on the worker); gained layers keep the node's replica state (logged) |
| Anything else (restart, new node, lost state) | each active layer's restore point; warm-only nodes, their hosted layers' |
| Layers with different restore points | the restore point of most of them (logged with each layer's restore point and backup round, as information for a warm copy; per-layer assembly into one runner is M4) |
| No valid backup | the held payload, logged loudly |

A backup file that cannot be served is marked invalid, loads still queued
from it are dropped, and those nodes are planned again from the next best
source.

### 8.4 Orchestrator and whole-cluster restarts

- At start the orchestrator holds the catalog's primary backup (the restore
  point of most layers, checked against its size and SHA-256; a damaged file
  is marked invalid and the next tried) instead of the configured restore
  file, and logs every layer's restore point. With no valid backup it logs an
  `[alert]` and uses the configured file (the pre-D7 path).
  `NM_OWNER_BACKUP_RESTORE=0` turns restoring off and keeps the backups.
- It resumes the placement recorded in `load-sources.json`, so workers that
  kept running are not reloaded.
- Workers that restarted too are loaded per 8.3: each layer group from its
  own owner's backup, not by merging whole runners.
- D9: restore depends on layers, never on nodes. When the recorded nodes are
  gone, the planner places the network on the nodes available now and each
  node loads its layers' restore points.

### 8.5 Warm copies (the cost of #130's refresh)

With the backups on, warm-only copies are refreshed by the orchestrator from
the latest backup on the store, never by asking an owner for a new export.
Each heartbeat tells workers so, and they stop their own owner-export
refreshes. A copy is reloaded only when a newer backup of its layers exists
and its last load is older than `NM_OWNER_BACKUP_COPY_REFRESH_SECS` (default
1800; 0 = never). Only one copy refresh per network runs at a time, and none
while any other load of it is queued.

Load for the shared brain (two owners, five copies). Backups are compact
JSON. The held payload, 647 MB, is compact; the 2.7 GB export streamed from
cpu-c on 11 Dec (about 10 min) was pretty JSON. A backup is therefore
estimated at about 0.65-0.7 GB and a few minutes per export, to be measured
on the first one.

- Owners: one compact export per owner per 15 min (cpu-c for layers 0-1,
  cpu-a for layer 2). If an export takes about a quarter of the 10 min, each
  owner spends about 2-3 min of every 15 on it, on one thread beside the
  stepping. Stepping waits only for the in-memory copy.
- Copies: no owner load. The orchestrator streams one backup file from the
  store to one copy at a time per network, each copy at most every 30 min:
  5 × about 0.65 GB per 30 min, about 1.8 MB/s on average, plus one decode
  and import on each copy.
- Before this, #130's owner-export refresh had five copies each asking an
  owner for a full export every 30 min.

### 8.6 The web UI

A runtime with an orchestrator address (production passes `--orchestrator`)
asks the orchestrator every 30 s which networks it runs and remembers the
answer in `<root>/coordination/cluster-networks.json`. For a workspace whose
id is one of them, the runtime:

- does not step its local copy;
- never writes `latest.snapshot.json` (autosave, explicit save and the
  shutdown flush);
- refuses Step, Save, Reset, New and Repeat. Start and Stop only record the
  desired state.

Until the first answer (or the first failure, with nothing remembered)
nothing is stepped. Genuinely local workspaces are unchanged.
`NM_RUNTIME_STEP_CLUSTER_NETWORKS=1` restores the old behaviour (rollback
only).

### 8.7 Age and alert

Every 60 s each network's worst backup age (the oldest restore point over
its layers) is published in `NetworkStatus.backup_worst_age_ms` and
`backup_stale` (heartbeats carry the age to workers too). Past
`NM_OWNER_BACKUP_STALE_SECS` (default 3 × the interval) the orchestrator logs
`[alert]`, repeated every stale period, and a recovery line when fresh
again. A layer with no backup at all counts after one stale period from when
the orchestrator first saw the network.

### 8.8 Rollout

1. Seed the store from the running owners before the release, so that the
   first start does not fall back to the held payload. For each owner:
   `aarnn_rust --fetch-network-snapshot <owner addr> <network> <file>`, then
   `aarnn_rust --register-owner-backup <dir> <network> <file> <layers> <owner>`.
   The first start has no load records yet, so every worker is loaded once
   from these backups (minutes old). Later restarts reload nobody who kept
   running.
2. Deploy the orchestrator with `NM_OWNER_BACKUP_DIR` set, and the web UI.
   The web UI guard does not depend on the switch, so deploy the two
   together.
3. Watch for `[alert]` lines and `backup_worst_age_ms`.

### 8.9 Limitations

- Operator config updates and live deployment transitions still reload from
  the held payload, as before D7.
- A node whose layers have different restore points loads the restore point
  of most of them; the rest come from that file's replicas (logged).
  Assembling one runner from several owners' layers is M4 (phase 5). Backup
  rounds (8.12) bring a network's owners' restore points to within one
  export of each other; they are no consistent cut.
- File-backed loads need workers that fetch payloads by reference (the
  release that added `FetchLoadPayload`).
- Requirement 2 (no node holds the whole network) is not met: each file is
  a whole runner, and the orchestrator streams files without holding them.

### 8.10 First-start stability (12 Dec 2026 incident)

The first D7 orchestrator start (12 Dec 08:10 UTC) reloaded every worker,
lost a layer's live state, and lowered the desired AARNN depth. The fixes:

- **Desired depth never ratchets.** A held owner backup carries the depth
  the worker's automatic depth controller was running at (1, or 0), not the
  configured one. The desired depth of a startup network is, first match
  wins:
  1. the spec's `desired_aarnn_depth` (recorded);
  2. `NM_ORCHESTRATOR_DESIRED_AARNN_DEPTH` (a whole number, every network;
     never recorded, so removing it falls back to the operator's own depth);
  3. the configured file's depth: the first of `network_path` and
     `config_path` (read before a backup takes its place) that is readable
     and a network configuration, so a snapshot as the network file does not
     hide a configuration as the config file (recorded). A spec naming
     neither has the orchestrator's own configuration, a runtime depth (5,
     never recorded) when it came from a snapshot (`--network`, or `--config`
     naming one);
  4. the depth recorded at an earlier start (`<network>/desired.json` beside
     the catalog), when the configured file is gone, unreadable, or a snapshot
     (a backup's or an autosave's runtime state);
  5. a configured snapshot's runtime depth (`[alert]`, not recorded);
  6. the loaded payload's runtime depth (`[alert]`, not recorded).

  Only a spec's or a configuration's depth is written to `desired.json`
  (with the model and rule). A network a worker reports before it is
  registered takes the variable or the recorded settings, never depth 0.
  With neither (no spec, no `desired.json`, no variable) it runs at its
  newest intact backup's runtime depth, never below `NM_AARNN_MIN_DEPTH`
  (default 1, never below 1), or at that floor without a backup, with an
  `[alert]`; that depth is never written to `desired.json`. Each entry
  records its runtime depth (`aarnn_depth`) when the backup is written or
  registered; an older entry's is read only then, once, from the leading
  `net` object of its file (at most 16 MiB, never the weights). Opening the
  store reads no backup file, so with the variable set a start reads none
  beyond what restores need.
- **Startup gate and settle window.** No placement pass runs, and no
  reported network is auto-registered, until the startup networks are
  registered (joins are accepted meanwhile). Opening the gate resets every
  peer's last-heartbeat and last-seen time, so a held lock or a slow start
  evicts nobody for the gap. Then placement waits until every
  node named by the load records, by the restore points' `source_node`s, or
  by a layer pin has joined, or `NM_ORCHESTRATOR_PLACEMENT_SETTLE_SECS`
  (default 120, 0 = off) has passed (`[alert]` listing the missing nodes).
  This includes networks known only from their owner backups. With backups
  on, a network the orchestrator holds no payload of and has no backup for
  (one only workers run, from `NM_BRAINS` without a spec) is placed on the
  nodes that report running it, each keeping its live state: its record is
  adopted from the reported fingerprint and it gets a placement-only load,
  so the network has a distribution, expected fingerprints, ingress and then
  backups, as before D7. Every such node is adopted, a node planned as a
  warm copy too (demoted placement-only), so none keeps stepping a layer it
  owned beside its new owner. A worker's report names the layers it hosts,
  not which of them are warm, so the planner, not the report, picks the
  owners: a layer whose owner becomes a warm copy continues from the new
  owner's copy. Adopting a node stops it running live every layer it reports
  but is not planned to own, and such a network has no other copy, so a node
  is adopted only when each of those layers is reported by its planned owner
  on another node. Otherwise it is left running as it is
  (`LoadPlan::Unavailable`, one `[alert]`) until those owners run the
  layers: for example a node running [0, 1] planned as a warm copy of [0],
  while the planned owner of [1] runs only [0], keeps running layer 1 rather
  than dropping its only live copy. With no such node it is not placed (one `[alert]`
  per network while it stays so). An empty held payload is never sent as a
  restore (`LoadPlan::Unavailable`, one `[alert]` per network and node until
  its plan changes).
- **A restarted primary stays.** A connected primary owner that rejoins
  without the network (its worker restarted) is restored where it is from
  the restore points of the layers it hosted, when owner backups restore,
  every one of those layers has one, its active layers share one restore
  point and it fetches payloads by reference. A node before 0.1.40 can never
  be sent a backup, and a restore from several restore points loads one and
  runs the other active layers from its replicas, which are then never
  backed up (only a restore point's layers are authoritative; assembling
  layers from several backups is M4): it happens, for example, when a layer
  was promoted on the primary after the previous owner's backup and before
  the primary's own next backup. In both cases the rule below applies at
  once. Before, the pre-D7 stale-primary rule
  moved its layers to the nodes still running the network: a warm copy older
  than the newest backup was promoted, another node reloaded, and the
  restarted worker became a warm copy (local end-to-end run against 388aa55
  workers, 12 Dec 2026). Without restore points the rule is unchanged.
  The restore keeps the layers for a window sized by the restore payload the
  node was issued: its bytes at 8 MB/s plus 120 s, never less than
  `NM_PRIMARY_LOAD_GRACE_SECS` (default 60 s) or the optional floor
  `NM_PRIMARY_RESTORE_GRACE_SECS` (unset in production). The rate and the
  allowance come from the 12 Dec 2026 measurements: owner backups of
  1.4-2.93 GB (shared L1 from cpu-a 2.93 GB, L0+L2 from cpu-c 1.85 GB, banc
  and tenant from gpu-b about 1.4 GB each) take 72-113 s to write, about
  26 MB/s, relayed through the orchestrator over one 1 GbE link from NFS on
  cpu-b. A restore takes that relay the other way and the worker then parses
  the JSON, so the window assumes a third of that rate, and the 120 s cover
  the worker's start and rejoin, the command's delivery, a serving slot and
  building the runner. The shared brain's L1 gets 487 s (about 8 min), L0+L2
  352 s, banc and tenant 295 s (about 5 min); a small network gets 120 s.
  While the node takes data frames of that network's payload, the window
  stays open until 120 s after the last frame, up to twice its length, so a
  slow fetch is not cut off and a stuck one cannot hold the layers forever.
  The window opens on the first pass that finds the primary connected but
  not running the network since it last reported it, not when it became
  primary. That is normally the pass that issues its restore; after a
  `join`, which keeps the node's last metrics, the window can open a
  heartbeat before the restore is issued (the next heartbeat clears them),
  and the 120 s minimum covers that gap. Only a report of the network closes
  it (or the layers moving): a rejoin does not open a new one. A primary
  that is still not reporting the network when the window ends (its restore
  was refused for memory, it ran out of memory, its backup could not be read
  or fetched, or it crashed while importing and restarted before eviction)
  is stale: the rule moves its layers to the nodes still running the network
  (a node that holds a layer warm beside live layers is promoted
  placement-only), the primary is unloaded, and the expiry is logged once
  as an `[alert]`. When no other node runs the network the layers stay
  placed on the primary, and the alert says so.

  Accepted limits:
  - *The pause.* While a window is open the primary's layers have no live
    owner: they do not step until the restore applies or the window ends,
    even when a warm copy of them exists on another node. That lasts up to
    the window, or twice it while the fetch progresses: about 8 to 16 min
    for the shared brain's L1 (2.93 GB). The trade is a pause instead of
    moving the layers onto older warm copies and churning every node that
    hosts them. A drain or handover hook for planned restarts (the owner
    hands its layers to a warm copy that it first brings up to date, then
    restarts) is the follow-up that removes the pause.
  - *A late finish.* A window that ends while the worker is still parsing
    (near the cap) makes the stale rule promote another node and queue an
    `UnloadNetwork` for the primary. If its import completes first, the
    primary steps as an owner beside the new one for about one heartbeat,
    until the unload applies: the race the stale rule has always had.
  - *Orchestrator restarts.* The windows are kept in memory only: an
    orchestrator restart opens a new window for a primary still restoring.
- **Networks known only from their backups.** A network with an owner backup
  catalog that is not in the startup spec (for example `drosophila_banc_0`,
  auto-registered when gpu-a's worker joins) counts as known: its pins and
  forced restores are accepted at startup, it is registered with at least
  the layers its catalog holds, it resumes its recorded placement (or its
  restore points' sources), and it is placed from its backups.
- **Operator layer pins.** `NM_ORCHESTRATOR_LAYER_PINS` is JSON
  `{"<network>": {"<layer>": "<node>"}}`, for example
  `{"neuralmimicry-shared-snn":{"0":"native-cpu-c","1":"native-cpu-a","2":"native-cpu-a"}}`.
  A pinned layer is actively owned by its node whenever that node is
  connected, overriding the records, the catalog seeding and the planner; the
  previous owner keeps it as a warm copy and every other node hosting the
  network keeps its warm copies. A single-node network goes to the connected
  node pinned for most of its layers. Pinned nodes are waited for in the
  settle window; a missing one gets an `[alert]` and its layers are placed
  normally until it joins. Only malformed JSON fails startup. An entry whose
  layer key is not a whole number or whose node is not a non-empty string, a
  network the orchestrator neither runs nor holds backups of, and a layer
  beyond the network's layers are each logged as an `[alert]` and ignored
  (a network known only from its backups has its layers checked when it
  registers). Give each orchestrator only the pins of its own networks.
- **One-shot forced restore.** `NM_OWNER_BACKUP_FORCE_RESTORE` is JSON
  `{"<network>": {"<node>": <catalog seq or import>}}`, for example
  `{"neuralmimicry-shared-snn":{"native-cpu-c":5}}`. The node loads exactly
  that backup with its planned layers, replacing its live state (it wins
  over keeping or adopting live state). The entry must hold every planned
  active layer of the node; otherwise the node is handled normally, with one
  `[alert]` per placement, and the directive stays pending. The forced load
  must be delivered and applied, never confirmed from what the node already
  ran. A node that may already run the forced bytes (its record's payload is
  that entry, an entry or held payload with the same bytes, or it reports the
  forced load's fingerprint) is first sent `UnloadNetwork`, and the forced
  load once it no longer reports the network. Salting the fingerprint is not
  possible: every worker release (388aa55 included) verifies a fetched
  payload against `network_load_command_fingerprint(payload, layers,
  redundant, depth, model, rule)`, so a salted fingerprint fails the fetch,
  and a worker never re-applies the bytes it last loaded, so an identical
  load would change placement only. Every release supports `UnloadNetwork`.
  The directive is confirmed only by a report of the forced load's
  fingerprint after the node was seen not running it; if the placement
  changes before then, the load is planned again from the same entry. Pin
  the layer to the node as well: a single-node network placed by the nodes
  that report it may move while the node is unloaded, and the directive then
  stays pending. The forced load's record names its backup
  (`forced_seq`): an orchestrator restarted after the node applied it and
  before it was confirmed confirms it when the node reports that load,
  without unloading and applying it again. Once confirmed it is recorded in
  the catalog (`forced_restores`, keyed by node and seq, or node and SHA-256
  for an import) and skipped on every later start, even if the variable is
  still set. A failed write of that catalog is an `[alert]`; the
  confirmation stays in memory and the placement pass writes the catalog
  again every 30 s until it lands. Only malformed JSON fails
  startup; an entry that is neither a seq nor an import, an unknown network,
  or a backup the catalog does not hold is logged as an `[alert]` and
  ignored.

  An import registers a preserved snapshot first:
  `{"import":"<path relative to NM_OWNER_BACKUP_DIR>","layers":[0],"source_node":"native-cpu-c","sha256":"<hex, optional but checked>"}`.
  At startup, after the store opens and before any placement pass, the
  imports are resolved without the cluster lock, in a blocking task: a file
  on the store's filesystem (`imports/` inside the store is) is digested
  where it is; one elsewhere is copied into the network's directory and
  digested. Under a short lock the result is installed (the file or its copy
  renamed to its sequence name: a new catalog entry that is the restore point
  of the given layers only) and the catalogs are written after it. A file on
  the store's filesystem is therefore moved into the store, and the log says
  so (a copy's log says the original can be removed); a failure or a crash
  before the install leaves it where it is. An import is never read again
  once registered or applied: it is recognised by its SHA-256 when given or
  known, else by its path, size and modification time (by its path once
  moved), recorded in the catalog's `imports`, and the newest entry with its
  digest is reused. A file more than one network names is copied for each
  (a rename could serve one). A symbolic link is refused, never renamed or
  followed. A missing file, a link or a digest mismatch is an `[alert]`;
  that directive is skipped and the file is left where it is. The entry is
  never pruned while its forced restore is pending.
- **Placement-only changes send no payload.** A node that runs its issued
  load and keeps live layers (an owner gaining, losing or demoting layers),
  or a warm copy that stays warm, is sent an empty payload: every worker
  release with `FetchLoadPayload` (including 388aa55) applies an empty payload
  to an existing network as a placement-only change and reports the
  fingerprint over the empty bytes. Before, the gigabytes it had loaded were
  resent. The record keeps the live state's backup and age, and the
  fingerprint it changes (`placement_base`) with up to eight earlier
  fingerprints of the same live state (`placement_chain`): the node counts
  as running while it reports any of them, so a second change planned before
  it applied the first is placement-only too, and is delivered whichever of
  them the worker reports when it applies the first. A placement-only load
  is dropped when the worker reports none of them (it restarted and would
  apply the empty payload to a fresh or provisional network); its record is
  kept and the next pass plans from what the worker reports. A worker that
  cannot fetch payloads by reference (before 0.1.40) is never sent an empty
  payload: it is sent the bytes its live state came from again (identical
  bytes change its placement only), and a placement-only load queued before
  that was known is dropped and resent so. Such a worker never receives a
  backup file (no file is read under the cluster lock), so a live state
  restored from a backup keeps its old placement there, with a `[warn]`.
- **Sticky placement.** With restores on, a network without load records
  starts each layer on its restore point's `source_node` (an entry's layers
  stay together; layers without a backup join the node holding most layers).
  A complete active placement is kept when the eligible set only grows: the
  newcomers get warm copies, and a layer without a warm copy gets one on
  another eligible node instead of a replan (a moved owner restores from its
  last backup). `NM_PLACEMENT_REPLAN_ON_GROWTH=1` restores the old replan.
  Nodes are taken in sorted order, so the planner's home node and every tie
  are deterministic. Owners are never spread onto late joiners
  automatically: when a kept placement's active layers sit on fewer nodes
  than the eligible nodes (connected pinned nodes included) could carry, one
  `[alert]` per network names `NM_PLACEMENT_REPLAN_ON_GROWTH=1` as the
  opt-in.
- **Adopting live state.** A node without a load record that the catalog
  names as the source of the restore points of all its planned active
  layers, that reports a non-zero load fingerprint and hosts those layers,
  keeps what it runs: its record is built from the reported fingerprint and
  it gets a placement-only load that corrects its layers and depth. It must
  report hosting every planned active layer (an empty report is unknown and
  never adopted). A forced restore wins over adoption.
- **Backup provenance.** Each record lists its `authoritative` layers: those
  restored from their restore point (or from the held payload when they had
  none), forced by an operator, adopted, or kept through placement-only
  changes. A layer a running node gains placement-only because it is now the
  layer's planned active owner and still holds a warm copy continues from
  that copy: it is authoritative from when the change applies (backups wait
  until the node reports it), with one `[alert]` naming the restore point it
  diverges from (seq, source node, step) and the backup the copy was last
  loaded from. The promoted layer's line starts when the change is issued
  (`promoted_at_ms`): a backup another node wrote of it before then (the old
  owner's last one) never overtakes it, so the next pass keeps the node and
  its other live layers. A layer pin moving a layer onto a warm holder is the
  same case. An old owner's backup that finishes after its layers moved
  off it is discarded, or recorded for the layers it still owns only. A gained layer the node did not hold warm is authoritative
  only if its replica came from the layer's restore point. Never
  authoritative: a warm copy refresh, a copy an empty held payload made (a
  legacy record), and a layer run only from a replica while another node is
  its planned owner. A pure warm copy made the owner has no live layer to
  continue and is restored from the restore point; churn before settle
  cannot promote anything because no pass runs before settle. Only
  authoritative layers are backed up from an owner; others get one
  `[alert]`. Records written before this change are trusted for their
  active layers if they carried a payload, not if they were an empty held
  payload. Catalog writes are serialised per network by a generation
  counter, so an older catalog never replaces a newer one.
- **Bounded payload fan-out.** The orchestrator streams at most
  `NM_LOAD_PAYLOAD_FETCH_CONCURRENCY` (default 2) load payloads at once.
  A load with an active layer (or a whole-network load) takes a free slot
  before any warm copy. A queued fetch's stream opens at once and gets an
  empty keepalive frame every 10 s, which every worker release (388aa55
  included) accepts, so its 30 s idle timeout does not fire. Before each
  frame the stream checks that its exact load is still queued: a superseded
  stream stops mid-flight with `ABORTED`, and the worker takes the
  replacement from a later heartbeat. A worker that takes no frame for 60 s
  frees its slot.
- **Liveness.** A worker is evicted after `NM_ORCHESTRATOR_PEER_EVICT_SECS`
  (default 60, never below 20) without a heartbeat. Before, the limit was
  20 s, while a heartbeat RPC times out after 8 s and a multi-GB fetch can
  delay several in a row. A node whose payload stream took a data frame
  within that window is not evicted (opening a stream and the keepalives of
  a queued fetch do not count; only frames with payload bytes do). Peer maps and backup freshness keep the 20 s limit. An evicted
  node's load records are kept for `NM_ORCHESTRATOR_EVICTED_RECORD_GRACE_SECS`
  (default 600, 0 = off). A node back within the grace that still runs its
  load gets a placement-only change and keeps its live state instead of a
  reload. A record is not trusted, and the node is restored as if it had
  none, when a layer the plan keeps active on it, and whose authoritative
  line it holds, has a restore point written since by another node (not the
  backup it loaded): its live state of that layer has diverged.
- **Stall discount (non-blocking loading, PR-5).** Silence that a known
  stall explains does not count towards that window. The orchestrator
  journals its own stalls: every cluster-lock hold of 1 s or more (recorded
  as the guard drops, before any waiter gets the lock), the heartbeat
  handler's own wait for the lock, and runtime stalls, seen as a 250 ms tick
  that runs late by 1 s or more. A worker's heartbeat now reports the loads
  and imports it is running (`Resources.loads_running`,
  `load_bytes_running`), so a node that went quiet while it loaded gets
  `NM_ORCHESTRATOR_EVICT_LOAD_GRACE_SECS` more (default 60). The discount
  is the journaled stall time inside the silence plus that grace. It is
  capped at `NM_ORCHESTRATOR_EVICT_STALL_MAX_SECS` (default 120), so a dead
  node is evicted at the latest after window + cap (180 s by default)
  whatever the stalls. Each kept node gets a `[warn]` line naming the
  excuse, repeated every 10 s while it is kept. A node evicted with a
  discount, or at the cap, is logged as such, and so is one heard again.
  Peer maps and backup freshness keep their 20 s limit, undiscounted.

### 8.11 Retired networks

A network is retired with `--cluster-control-action retire`. The runbook
is [retire-network.md](../runbooks/retire-network.md). The retire first
confirms a central backup: a final backup it takes itself, or else the
newest confirmed one. It then writes `owner-backups/<network>/retired.json`,
unloads the network from every holder, and the orchestrator forgets it.
Its catalog is renamed to `catalog.retired.json`.
The store does not load a tombstoned directory's catalog or restore its
network. Worker reports do not re-register it. A startup spec for the same
id is a new release only when its deciding digest differs from the retired
generation's. The deciding digest is `prepared_sha256` when the spec
declares one, and `source_sha256` otherwise. In that case the old
directory is moved to `owner-backups/_retired/<network>-<UTC>/` and the
new release starts fresh. No file is deleted. A preparation that is not
deterministic gives a new `prepared_sha256` each time, so it counts as a
new release.

Once its tombstone is written, the network is in the store's retired set at
once, so a retire that stops early (a panic) still pins the tombstone's
restore points against pruning. A drop guard clears the retiring mark in
that case.

The orchestrator reads the tombstones before it first serves its status,
so a restarted orchestrator lists its retired networks and refuses worker
reports of them while the store is still opening. When the store opens it
also renames the catalog of any tombstoned directory that still has
`catalog.json`, which happens if the orchestrator stopped between the
tombstone and the rename.

Owner backups serialise per network, through a gate that each network has
on its own. Exports also serialise per owner node: a node streams one
backup at a time, so two export memory peaks never meet on one worker. A
network's gate is always taken before the owner's export slot. A retire
marks its network as being retired before it takes the gate. The scheduler
passes by any network whose gate is held (`try_lock`), so it never waits
behind a retire and other networks' backups go on. A backup that starts or
finishes while its network is retired, being retired or no longer
registered touches nothing. A fresh catalog is
never started over one on disk: a catalog that is not in memory is read
first, and one that cannot be read refuses the backup. Backup files are
written as new files and never replace one already there:
- First a hard link from the temporary file.
- Where the filesystem refuses links, `renameat2(RENAME_NOREPLACE)`.
- Where that flag is unsupported (`EINVAL` on NFS, `ENOSYS`,
  `EOPNOTSUPP`), a check and then a rename, with an `[alert]` once per
  filesystem that the guarantee is weakened (it names both errnos). Only
  `NotFound` from the check means the name is free; any other error
  (`EIO`, `ESTALE`, `EACCES`) fails the placement.

A transfer that fails, times out or is cancelled removes its temporary
file. A reserved name already on disk is kept, and the next free name is
reserved. A retired network's catalog is never written again. The rename
to `catalog.retired.json` is serialised with that network's catalog
writes, through a per-network I/O lock. The generations map that the
cluster lock reads is never held across I/O.

Some backup files end up in no catalog: one placed after its transfer was
abandoned (a timeout or a cancel), and one a scheduled backup wrote while
its network was being retired (kept even when the retire is then
refused). Each is logged at `[warn]` with its path and never removed
automatically.

The web UI remembers the networks the orchestrator runs, is building or
retired (`_coordination/cluster-networks.json`, with a `format` marker).
Ids only join that set, so an empty, partial or unreachable registry never
makes a cluster network local.
- A file without the marker comes from an older release, which replaced
  the ids on every answer. It seeds the ids but decides nothing.
- The set is decided by an answer whose `startup_networks_known` is true.
  That answer also names every network with an owner-backup catalog
  (`backed_up_networks`, retired ones excluded), and those join the set
  too. Only a network that registers solely from worker reports and has no
  catalog is missing from it until it registers.
  From an older orchestrator, which does not send it, the set is decided by
  an answer that runs a network, or by one running none that has held for
  two minutes (a failed refresh starts that window again).
- Until the set is decided, no workspace is stepped or written.
- Each workspace handle takes its cluster flag from the set when it is
  built. Every snapshot write checks the set: creation, controls,
  imports, autosaves and the legacy migration. Deletion checks it too. So
  no request can write or delete a cluster network's or an undecided
  copy's `latest.snapshot.json` or baseline.
- Only `NM_RUNTIME_LOCAL_NETWORKS` (per id) or
  `NM_RUNTIME_STEP_CLUSTER_NETWORKS=1` (every copy) makes a cluster network
  local again.

### 8.12 Incremental backups and backup rounds (29 Dec 2026)

The plan and its measurements are in
[incremental-owner-backups.md](../execplans/incremental-owner-backups.md).

- A line is the backups of one sorted layer group from one source node.
  Its first backup is full: the base. Later backups of the line are deltas
  of that base (`src/backup_delta.rs`): copy and skip runs of the base and
  zstd-compressed literals, computed while the owner's stream arrives and
  checked against the streamed length and SHA-256 before the file is
  placed. A delta is never of a delta.
- A new base is written when the base is older than
  `NM_OWNER_BACKUP_DELTA_REBASE_SECS` (default 21600, never under the
  interval), when the newest delta exceeds
  `NM_OWNER_BACKUP_DELTA_MAX_RATIO` (default 0.5) of the snapshot, or when
  the base is missing, invalid or replaced. `NM_OWNER_BACKUP_DELTA=0` writes
  every backup full.
- `catalog.json` lists deltas in `delta_entries`, each naming its base by
  sequence, file, size and SHA-256. A release that predates deltas keeps
  that list as it is and sees only the full entries. A delta is a restore
  point only while its base is listed and valid; retention keeps the base
  of every delta it keeps.
- Every reader composes a delta on the fly from one front-to-back read of
  its base: restore loads stream the composed bytes to the worker, so
  workers never see a delta. A restarted orchestrator keeps one composed
  copy (`.restore-<file>.snapshot.json`) of a delta primary for its
  startup restore.
- The owners of a network with several are backed up in rounds: when one is
  due, the others follow at once, and their entries record the round's id
  (`round`). Before, each owner had its own cadence, so the restore points
  of a network's layers were up to an interval apart.
- A node that refused a warm copy of a network for memory is not sent a
  newer backup of it while it still lacks the room for it. Each new backup
  had given the warm load a new fingerprint, so warm nodes of the shared
  network were sent, and refused, every new backup (each one logged as a
  load from different restore points).
