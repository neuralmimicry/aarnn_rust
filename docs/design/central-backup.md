# Central backup of running networks (D7)

Status: design and phase plan. Phase 0 (the interim fetch tool) is implemented
on this branch. The block format, loader and streaming load it builds on are
specified in `docs/design/streaming-shard-load.md` (sections 2, 3 and 5; PR
#122). This document states what the central backup must guarantee, how it
does so at any network size, and in which order it is built.

## 1. Why: what production does today (11 Dec 2026)

- The shared brain's canonical `latest.snapshot.json` on the qc01 PVC is
  written by the web UI's **local** `RunnerEngine`. That engine steps its own
  copy of the network and receives none of the cluster's NAO or Gail input.
- The orchestrator restores from that file when it starts (9 Dec 07:22) and
  holds the result as the `LoadNetwork` payload (647,352,581 bytes). Nothing
  replaces the held payload afterwards (`network_snapshots` is written only
  at startup, on `New`, and by the config merge derived from it).
- Workers keep no state of their own: no `--network`, no
  `NM_RUNTIME_WORKSPACE_BINDINGS`, no `NM_DURABLE_SHARD_ROOT`. A restarted
  owner (sm00 10 Dec 23:31, qc02 23:43, qc00 11 Dec 08:42) fetched the same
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
   acceptable only as an interim tool at today's sizes (phase 0).
4. **Logically central, physically sharded.** One catalog (cluster manifest)
   per network and cut; the blocks go to one or more store nodes chosen by
   capacity. Today that is qc01 alone, and the interfaces allow many.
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
runner's storage in place (no `Snapshot` struct). Until those exist, phase 1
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
  qc01 alone). Joining or draining a store node moves only about `1/n` of the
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
  included. Phase 1 separates the two: a running worker's assignment is
  identified by network, layers and placement generation; the restore
  source (a cut) is consulted only when a worker loads an assignment it does
  not already run.
- **An orchestrator restart** reads the latest complete cluster manifest root
  from the store (a small pointer file, rewritten by rename on publication) and
  restores from it. It never reads blocks.
- **Bit-identity**: a restore with the same partition shape is bit-identical.
  A re-partitioned restore is bit-identical once growth and placement draw from
  per-row-group random streams (plan M4 item 2); until then a re-partitioned
  restore continues correctly but not bit-for-bit.

### 3.5 The web UI and single-node workspaces

- A workspace bound to a cluster network stops stepping its own copy. The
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
   - The copy-discipline PR's opt-in owner backups (`NM_OWNER_BACKUP_DIR` on
     the orchestrator) run the same transfer periodically: one verified JSON
     file per network, taken from the owner of most layers. They are complete
     only while one worker actively owns every layer; production's shared
     brain has two owners. Phase 1 replaces them.
1. **Block format and store (single store node).**
   - The container and block codecs of load design §3, with an encoder over a
     paused runner. This phase pauses for the whole encode: no copy, no JSON.
   - The block service on qc01, the cluster manifest and its publication, and
     a restart of a single owner or of the orchestrator restoring from the
     latest complete cut instead of the held payload.
   - The web UI stops stepping cluster-bound workspaces.
2. **Incremental checkpoints**: dirty tracking, `HasBlocks` and
   reference-counted retention.
3. **Copy-on-write cut** (3.2 steps 2-4), so the pause is bounded by the
   window.
4. **Placement-aware restore**: re-plan onto the available nodes and
   re-partition by row groups (needs M4's row-group shards and per-row-group
   random streams for bit-identity).
5. **Replicated store**: rendezvous placement over several store nodes,
   repair, then erasure coding.

## 6. Tests

- Round trip: a cut restored onto the same partition is bit-identical to the
  saved runners (growth, morphology, plasticity and neuromodulation on).
- Restore onto fewer nodes, more nodes, and a node set disjoint from the one
  saved; the result matches the saved state (bit-identical once phase 4's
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
- The JSON restore file remains readable by old releases until phase 1 is
  deployed everywhere; the assembler can always derive it.
