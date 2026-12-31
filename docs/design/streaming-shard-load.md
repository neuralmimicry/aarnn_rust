# Streaming shard load and checkpoints (M3)

Status: design only, nothing implemented yet. Plan: `docs/execplans/rpi5-cluster-viability.md`, milestone M3 ("Streaming state"). It depends on M1, M2, M4 and M5.

Owner directive (11 Dec 2026): the node that loads a large network streams each shard's data straight to the node that owns it. No process loads the whole file, and remote nodes never need the shared file store.

Line references are to `origin/main` 06defc50. For every file cited here, that is identical to 47b4c88e, the base of the docs worktree. Shared-brain figures come from the 10-11 Dec audits in the ExecPlan:

- 10,121 neurons, hidden layers [2934, 6276], three execution layers;
- 20.81 M synapses in 85.1 M dense cells;
- 2.6 GB pretty JSON; 647 MB compact payload as held by the orchestrator.

---

## 1. Current load path

### 1.1 Where a network comes from, and who reads it

| Source | Reader | Code |
|---|---|---|
| `latest.snapshot.json` on the NFS PVC on cpu-b. Written by the web UI's local workspace runtime (`docs/execplans/shared-brain-output-silence.md:386-388`); the cluster restores from it at orchestrator start (ibid. 578-580). | Orchestrator (`NM_ORCHESTRATOR_NETWORK_SPECS.network_path`; production sets `NM_DISTRIBUTE_STARTUP_SNAPSHOT=1`, ibid. 376) | `build_orchestrator_startup_networks` (`src/main.rs:1587`).<br>`load_network_config_or_snapshot` (`main.rs:1302`) reads the whole file into a `String` (1303) and fully decodes it (1305).<br>`align_startup_snapshot_io` (`main.rs:1390`) may build a `Runner`, import, resize and export the whole network again (1471-1516).<br>Only without distribution, and above `LARGE_STARTUP_SNAPSHOT_BYTES` = 256 MiB (`main.rs:4577`), is only the metadata streamed (`startup_config_only_for_large_snapshot`, `main.rs:1272`). |
| The same file, or a copy, passed with `--network` (or a snapshot passed as `--config`) | Every worker. Node preload is on by default (`NM_PRELOAD_NODE_NETWORK`), and production workers use it (shared-brain-output-silence.md:360-365). | `main.rs:4706-5014`:<br>- `read_to_string` (4760), full decode (4855), `import_snapshot` (4864);<br>- every layer assigned (4918-4919);<br>- inserted as a provisional network that steps and grows (5010). |
| A snapshot uploaded through `UpdateNetwork{config}` | Orchestrator | `src/distributed.rs:14013-14121`:<br>- full decode under the cluster state **write** lock (13980, 14050);<br>- stored as the held payload (14055) **and** as `NetworkStatus.config_json` (14048);<br>- one copy per hosting node in commands (14111). |
| A live worker (`StreamNetworkSnapshot`) | Orchestrator, for deployment transitions | `fetch_live_network_snapshot` (8937) assembles the whole JSON (`collect_snapshot_stream`, `src/snapshot_transfer.rs:237`).<br>`payload_with_updated_deployment` (1770) or `snapshot_with_network_config` (2495) then decodes and re-serialises it, and the result replaces the held payload (10959-10962). |

### 1.2 What is sent to whom

1. **Placement** (`rebalance_networks_locked`, `distributed.rs:10895`):
   - builds one `NetworkCommand{LOAD_NETWORK}` per target node (proto `distributed.proto:458-492`);
   - each command gets `config_json: config_json.as_bytes().to_vec()`, a private copy of the whole held payload (11391 for single-target networks, 11529 for sharded ones);
   - `layers` is active ∪ warm backup (`hosted_layers_for_assignment`, 4361), and `redundant_layers` holds the backups.
2. **Heartbeat response** (13532-13572, `pending_load_delivery` 682-702):
   - payloads ≤ 1 MiB go inline;
   - larger payloads go by reference (`payload_bytes`, `load_fingerprint`; `src/load_payload.rs:41-55`) when the worker sets `HeartbeatRequest.load_payload_fetch` (`main.rs:5709`);
   - otherwise the whole command is resent inline every 30 s (`LOAD_INLINE_RESEND_AFTER`, 678).
3. **`FetchLoadPayload`** (proto:49, 494-505). The worker calls the orchestrator and gets 1 MiB `LoadPayloadChunk`s cut from the queued command (`distributed.rs:13674-13726`, `load_payload.rs:59-73`).
4. **The worker**, in its command task (`main.rs:5509-5544` → `resolve_load_by_reference`, `distributed.rs:11675`):
   - assembles the entire payload (`load_payload::assemble`, `Vec::with_capacity(expected)`, `load_payload.rs:79-141`);
   - fingerprints it (FNV-1a with a length prefix, `distributed.rs:6454-6466`, 6494-6512);
   - decodes it once (`decode_config_payload`, 6355: a metadata pass, then the full `Snapshot`, `src/runner.rs:657-672`);
   - hashes the decoded checkpoint (`snapshot_fingerprint`, 6334);
   - imports it into a `Runner` of the **whole network** (12139-12150, or 11953 for an existing one). `layer_range` only selects which layers are stepped (12164-12169).
5. **Steady state**: one `SpikeBatch` per owned layer to every host (or only to consumers with M5, #127). Placement roles reach workers in `NetworkPeerList` (M5 adds field 3, `peer_layers`).
6. **Export**:
   - `get_network_snapshot` (14403) captures with a full `runner.snapshot()` clone (2753) and pretty-prints it (2764);
   - `StreamNetworkSnapshot` only frames the finished string (`SnapshotChunkEncoder`, `snapshot_transfer.rs:30`);
   - `GetClusterNetworkSnapshot` (14626) collects every active shard's whole snapshot into orchestrator memory (14846-14852), and each worker decodes its captured snapshot again for cut evidence (`local_cut_evidence`, 2814).
7. **Autosave**: every `autosave_steps` steps (default 10, 774-776), a worker with a workspace binding exports the whole snapshot (12950-12958), and `persist_workspace_snapshot` (859) writes it atomically.

### 1.3 Where whole-network copies are materialised

**Orchestrator:**
- `HeldNetworkPayload.payload` (1621-1626).
- One private payload copy per queued `LoadNetwork` (11391, 11529, 9258, 14111), so up to one per worker.
- A whole snapshot in `NetworkStatus.config_json` after an `UpdateNetwork` load (14048). It is cloned on every `GetSystemStatus` call (14230) and returned to the caller.
- Full decodes:
  - at startup (`main.rs:1305`, `1471`);
  - on upload (14050, under the write lock);
  - on deployment and config rewrites (1774, 2497);
  - on every re-plan (`placement_units_from_payload` decodes the whole snapshot for positions, 2013-2034);
  - on live and cluster snapshot assembly (9021, 14852 once per shard).

**Every hosting worker** (with today's `desired_shards = 0` that means every worker, plus warm copies everywhere: `ensure_selected_targets_represented`, 4383-4420):
- the payload `Vec`, the decoded `Snapshot` and a full `Runner`. Import peaks at ~55 B/cell: 4.7 GB for the shared brain, 2.0 GB with #124. Part of that peak is the `Runner::new` built from the snapshot's config before the import replaces its matrices (counted as the "initial" term in #124's `estimate_runner_memory`) and the dense u32 presence matrices that #124 converts with `PresenceCounts::from_dense`;
- export peaks at ~62 B/cell (`snapshot()` clone plus pretty JSON): 7.5 GB, 5.9 GB with #124.

### 1.4 Which nodes need the shared store

- the orchestrator (startup network and I/O-contract paths, `main.rs:1331-1351`);
- every worker started with `--network` or a snapshot `--config` (`main.rs:4713-4779`);
- the web UI runtime, which writes the file.

A node without the mount can only get a network through the orchestrator's held payload, so the orchestrator must hold every network.

### 1.5 Consequences

- Transfer volume is H × payload, all from one uplink: 6 × 647 MB ≈ 3.9 GB through the orchestrator, or 6 × 2.6 GB through cpu-b when workers preload over NFS.
- Every rejoin refetches the whole payload: cpu-c fetched 647 MB (12.86 M connections) on 10 Dec.
- Integrity relies on FNV-1a and `DefaultHasher` fingerprints (6315: "only compared within one process"). There is no cryptographic check.

---

## 2. Target flow

### 2.1 Roles

- **Orchestrator (control plane only).**
  - Holds a `CheckpointRef` and the checkpoint's **manifest** (bounded, §8) per network, never a payload.
  - Plans from manifest sizes, issues load sessions and tracks readiness.
  - Never opens a checkpoint, never decodes one, and needs no store mount.
- **Loader.** Any process that can read a checkpoint source:
  - a `--checkpoint-loader` agent on the store host (cpu-b);
  - a worker holding a local copy;
  - an owner holding its own shard checkpoint (local restore);
  - a live runner: the web UI runtime, or a migration source.

  It advertises its sources, streams blocks point-to-point to receivers, and its memory is bounded and independent of network size.
- **Receiver.** The active owner or warm replica of a shard. It builds its runner directly from blocks.
- **Assembler.** Produces whole-network legacy JSON (UI download, downgrade, web UI) by pulling blocks, in bounded memory (§5.3).

### 2.2 Sequence (one load session)

1. **Register.** The registry entry gets `NetworkStatus.checkpoint` (a `CheckpointRef`: uri, format, size, mtime, content SHA-256 if known). `config_json` only ever holds a bare `NetworkConfig`.
2. **Choose a loader** (deterministic, from heartbeat capabilities, §7). In order of preference:
   - a node that holds the referenced container locally (an owner's own shard checkpoint makes that owner its own loader);
   - the store host;
   - any node whose `store_roots` cover the uri, lowest-loaded first;
   - the orchestrator itself only if `NM_ORCHESTRATOR_MAY_LOAD=1` and nothing else qualifies, still with the loader's bounded budget.
3. **Describe.** The orchestrator calls `ShardStateTransfer.Describe` on the loader.
   - Container: the loader reads the footer and returns the manifest.
   - JSON: the loader first scans and transcodes (§3.5) into a container it caches, then returns its manifest.

   The manifest arrives in bounded `ManifestFrame`s and is cached by `manifest_sha256`.
4. **Place.** Per shard, the M1/M4 planner picks an active owner and one anti-affine warm replica from manifest sizes (§4).
5. **Plan.** The orchestrator builds a `LoadSessionPlan`:
   - session id, manifest digest, plan digest, partition and topology generations, loader;
   - per receiver: role, layers or row-group ranges, halo ranges, `block_set_digest`, optional `relay_to`, expected resident bytes and routes.

   Each receiver gets only its own assignment, in a heartbeat `NetworkCommand{LOAD_SHARD_SESSION}`; the loader gets `SERVE_CHECKPOINT`. Both are capability-gated (§3.7).
6. **Admit.** The receiver calls `monitor::admit_allocation(expected_resident_bytes × 1.1)` (`src/monitor.rs:633`). On failure it reports `ADMISSION_DENIED` and the orchestrator re-places the shard.
7. **Stream.** The loader opens `ShardStateTransfer.Load` (bidirectional) to each receiver, with bounded concurrency (§2.6).
   - The first frame carries the receiver's pruned manifest; the receiver checks it against `block_set_digest` from the orchestrator's plan.
   - Then come data frames (≤ 1 MiB, each with its own SHA-256) in a fixed order: skeleton, matrix blocks, cell blocks, topology/morphology blocks, halo.
   - The receiver acks with credits once a frame has been **applied** (decoded into its runner), not merely received.
   - With `relay_to` set, the owner forwards each verified frame to its replica, so the loader's uplink carries the shard once.
8. **Import.** The receiver installs blocks into the final runner storage (§3.4), then runs the shared `finish_import`: the second half of today's `import_snapshot`, refactored so the classic and streamed paths run the same code.
   - It computes the state digest and reports `NetworkResources.{loaded_manifest_sha256, loaded_plan_digest, state_digest}`.
   - It calls `release_free_heap` (#124).
9. **Ready.** A network starts only when every active shard reports the same manifest and plan digest. Replicas stay quiescent (M1). Spike exchange is accepted only between hosts that report the current session's manifest digest, so shards from different checkpoints never mix ticks.
10. **Release.** The loader drops the session's state. The orchestrator keeps the manifest for re-placement and rejoin.

On **rejoin** (a worker restart), only that worker's shard is streamed. It comes from its local shard checkpoint if one is still valid, otherwise from a loader, or from the shard's replica acting as loader (a live-runner source).

### 2.3 What each receiver gets

| Phase | Shard unit | Receiver's block set | Why |
|---|---|---|---|
| Pre-M4 (production layer path) | whole layers | **every block**: a full copy | Growth, morphology and brain-wide reductions run on each host's copy of every layer (`partition_storage_blocker`, `runner.rs:27603-27623`; M5 design, "Fallback to broadcast"). Sending only owned layers would change results. |
| Pre-M4 with M1 | as above | full copy, but only on ≤ 2 hosts per layer shard | M1 bounds the number of hosts |
| Post-M4 | row-group ranges (sub-layer virtual shards) | owned row groups + halo cell state + skeleton | M4 makes growth and morphology shard-local through topology transactions |

What changes **before** M4:
- the orchestrator leaves the data path;
- only the loader touches the store;
- the receiver's transient drops to ≤ +10 %;
- with relay, the loader sends each byte once.

### 2.4 Cross-shard connectivity, halo and routes

- **Edge ownership is incoming.** An edge (pre on shard A, post on shard B) is stored once, in B's `W_*`/`PRESENCE`/`MORPH_SYN` blocks. This is the rule `install_shard_rows` already uses ("incoming weight rows", `runner.rs:27685-27728`). The receiver keeps each edge's global column index, so it needs no pre-side data to hold the edge.
- **Halo.** B's first step reads, for every pre-synaptic cell it references:
  - the delay/spike history, STP state and traces;
  - the membrane voltage for graded cells.

  This is the state `Runner::stage_remote_layer` admits each step (`src/layer_shard.rs` module doc). The loader sends these fields as read-only `CELL` blocks for the source row groups listed in B's block entries. Pre-M4 the halo is implicit, because each host has a full copy. After the first step the data plane refreshes the halo as it does today.
- **Routes.** Each edge block's manifest entry lists the pre-synaptic row groups it references (`sources`). The orchestrator inverts these into `consumers(row group) = {shards whose blocks reference it}`, adds the M5 read model (`LayerReadModel`: brain-wide reads, output stage), and sends each producer its `ShardRoute`s in the plan. Shard → node locations go in `NetworkPeerList.shard_directory` (new field 4; M5 uses field 3). Pre-M4, M5's `peer_layers` remains the route input.
- **Cross-shard mutations** (a released synapse boosting the pre-side axon segment, `boost_released_synapse_segments`, `runner.rs:862`) become messages under M4. The format already puts axon state with the pre owner and synapse records with the post owner, so M4 needs no format change.

### 2.5 After the load: growth and topology

- **Pre-M4**: unchanged. Each host grows its own copy, the known problem that M1 and M4 remove. The load only delivers bytes.
- **Post-M4**: the load commits topology generation G0 = the checkpoint's generation and partition generation P0 = the plan's. Growth proposals become phase-3.5 topology transactions (spec 13.2-13.3):
  - stable IDs come from per-shard namespaces held in the skeleton;
  - the owning row group or a new row group is chosen by the topology service;
  - route deltas (`consumers` additions and removals) are published per generation.

  Row groups are logical ranges and may outgrow their nominal size; the next checkpoint re-blocks them. Dense indices may compact, so the stable-ID column (`biological_neuron_ids`) is checkpointed per row group (spec 13.1).
- **Migration and replica seeding use the same protocol.** The old owner, or a replica, is the loader (`LiveRunnerSource`), and the session carries only the moved row groups.

### 2.6 Back-pressure and scheduling

- **Per receiver**, credit-based:
  - window = min(16 MiB, max(2 MiB, 2 % of `expected_resident_bytes`)) in frames;
  - credits return only after a frame is applied;
  - HTTP/2 stream and connection windows are set above the credit window (2 MiB / 16 MiB with `http2_adaptive_window`), so h2 never caps throughput below the credit window.
- **Per loader**:
  - global in-flight budget (`NM_LOADER_BUDGET_BYTES`, default 256 MiB);
  - at most `NM_LOADER_MAX_STREAMS` concurrent receivers (default 16), the rest queued;
  - egress cap `NM_LOADER_MAX_EGRESS_MBPS`: unlimited for an initial load, 50 % of line rate for a rejoin into a running cluster (the ExecPlan's 58 MB/s budget);
  - the source is read in one sequential sweep per container region; receivers whose credits are exhausted are skipped, not waited on.
- A receiver that stalls for longer than the idle timeout (30 s, as in `LOAD_PAYLOAD_IDLE_TIMEOUT`, `load_payload.rs:29`) is dropped from the sweep and resumes later (§6).

---

## 3. Format

### 3.1 Container

A single file, `*.aarnnckpt`, written sequentially and published by temp-file plus atomic rename (the `atomic_write_workspace_snapshot` pattern, `distributed.rs:805-832`, made streaming).

    header   64 B   magic "AARNNCKP", format_major u16 = 1, format_minor u16,
                    header_len u32, flags u32, block_alignment u32 (65536)
    block*          payloads, each starting at a 64 KiB-aligned offset (a multiple
                    of both 4 KiB and 16 KiB pages, so ranges can be mmapped or
                    read page-aligned on either Pi kernel)
    manifest        MessagePack, canonical (sorted maps, fixed integer widths)
    footer   64 B   manifest_offset u64, manifest_len u64, manifest_sha256 [32],
                    magic "AARNNEND"

- **Per-owner shard checkpoints** use the same container, holding only that shard's blocks.
- **A cluster checkpoint** is a small MessagePack **cluster manifest**: the shard map and per-shard container refs (node, path, manifest digest), plus the consistent-cut evidence. A loader accepts either form; a cluster manifest is a manifest whose block entries point into several containers.

### 3.2 Manifest

- **Identity and versions**:
  - format major/minor;
  - snapshot schema version;
  - writer crate version and git SHA;
  - **writer build features** (`growth3d`, `morpho`, `ui`): `Snapshot` fields are cfg-gated (`runner.rs:513-539`, 431-503);
  - numerical profile;
  - network id and checkpoint id (the manifest SHA-256);
  - source: JSON path with its SHA-256, size and mtime, or "runner export" with node and tick;
  - `t`, `t_ms` bits;
  - topology and partition generations (owner checkpoints).
- **Populations**: sensory, hidden *l*, output. For each: cells, `row_group_cells` (G, chosen by the writer so that the largest block per row group is about 1 MiB; readers must not assume a value) and the row-group count.
- **Matrices**: name (`w_in`, `w_hh_fwd[l]`, `w_hh_bwd[l]`, `w_hh_rec[l]`, `w_gap[l]`, `w_out`), post and pre populations, rows and cols.
- **Blocks**: `id`, `kind` (the high bit marks *required*), key (matrix or population, row group, part), `offset` and `stored_len` (or a container ref), `resident_len` (bytes once installed), `nnz`, `codec` (0 = none; reserved for later), `sha256`, and `sources` for edge blocks (delta-encoded pre row groups).
- **Placement summary per row group** (§4).
- **Digests**: block SHA-256s; a hierarchical content digest (row group → population → network, spec 8.5); and, for owner-written checkpoints, the writer's state digest.

### 3.3 Block kinds

| Kind | Key | Content | Sent to |
|---|---|---|---|
| `SKELETON` (required) | – | MessagePack (struct as map) of `Snapshot` with every per-cell and per-edge container emptied, the same idea as `skeleton_snapshot_json` (`src/neuron_shard.rs:684-702`). It keeps:<br>- `net` after profile backfill;<br>- `t`, `t_ms`, `rng_seed`;<br>- matrix shapes;<br>- global runtime state: neuromodulators, phases, world model, homeostat, `growth_queue`, `released_events`, early cells, spawn zones, ownership and growth-space maps, skull membrane, `procedural_reconstruction`, `feedback_map`. | every receiver |
| `EXTRA` (optional) | – | Raw JSON of top-level fields that `Snapshot` does not know (e.g. `connectome_labels`) | loader and assembler only; keeps JSON → container → JSON lossless |
| `W_DENSE` | matrix, row group | rows × cols f64 LE | post-cell owner |
| `W_CSR` | matrix, row group | `row_ptr u32[G+1]`, `col u32[nnz]`, `val f64[nnz]` | post-cell owner |
| `PRESENCE` | matrix, row group | Counters aligned with the `W_CSR` order; for dense blocks, `(col u32, count u32)` pairs. Maps 1:1 onto #124's `PresenceCounts`. | post-cell owner |
| `GAP` | layer, row group | `w_gap` rows (dense or CSR) | row-cell owner |
| `CELL` | population, row group | Columnar per-cell fields with a (field id, dtype, len) directory:<br>- `v`, `u`, `refr`/`izh_refr`;<br>- `syn_ampa`/`nmda`/`gaba`, `thr_offset`, `rate_ema`;<br>- `stp_u`/`stp_x`, `dend_ca`/`dend_plateau`, `x_pre`/`x_post`;<br>- `last_spk`, spike-history frames;<br>- `rate_h`, `since_growth_ms`, `since_last_bouton_ms`, `biological_neuron_ids`, `last_i_*`. | cell owner; halo subset to consumers |
| `TOPO` | population, row group | `Node3D` records (`src/topology.rs:83-88`) | cell owner |
| `MORPH_CELL` | population, row group | somas, axons and dendrites (MessagePack records, `src/morphology.rs:685-706`) | cell owner |
| `MORPH_SYN` | post population, row group, part | Synapse records with their **original flat index**, plus `syn_ax_len`/`syn_den_len`/`syn_myelin`/`syn_ax_steps`/`syn_den_steps` | post-cell owner |
| `CHANNEL` | shard | `ManagedChannelState` (`distributed.rs:2504`) at a cut | shard owner (owner checkpoints only) |

Field ids are additive. A missing field takes the classic `#[serde(default)]` value. An unknown *optional* block kind is skipped; an unknown *required* kind makes the reader refuse the checkpoint.

### 3.4 Exactness rules (for bit-identical loads)

1. **Floats are stored as raw IEEE-754 bits.**
   - Arrays are little-endian; the skeleton is MessagePack, whose f64 and f32 are written at the declared width, NaN payloads included.
   - CSR treats only the all-zero bit pattern as absent, so `-0.0`, subnormals and NaN payloads are stored and restored.
2. **JSON-sourced values are parsed exactly as the classic decoder parses them**: the same `serde_json::Deserializer`, with `next_element::<f64>()` inside the visitor.
   - `serde_json` is built without `float_roundtrip` (`Cargo.toml:29`), so text → f64 is not always correctly rounded, and a JSON round trip of a live runner can move a value by one ULP (`neuron_shard.rs:704-706`).
   - A container transcoded from JSON therefore equals the classic load bit for bit, and a container written from a runner equals the runner itself.
   - Enabling `float_roundtrip` is out of scope: it would change every existing JSON load.
3. **Order is preserved.** Flat lists (`Morphology.synapses`) carry their original indices; the receiver allocates the exact length from the manifest and fills by index.
4. **Profile backfill.** The JSON decoder backfills missing `NetworkConfig` fields from the biomimicry profile (`runner.rs:788-801`). The skeleton keeps `net` as a self-describing map, and a reader of an older container runs the same present-field backfill.
5. **Encodings are canonical**, so a block's SHA-256 is a content address. The receiver's post-import state digest re-encodes the runner's blocks and hashes them.
6. **Shared import path.** `import_snapshot` (`runner.rs:8591`; `import_snapshot_inner` on #124) is split into `install_parts` (weights, presence, per-cell, topology, morphology) and `finish_import` (everything from `rebuild_gap_routes` onwards, including #124's presence restore after the dimensions exist and the RNG re-seeds at 8597-8599 and 8954-8956).
   - The classic JSON path builds `ImportParts` from a decoded `Snapshot`.
   - The streamed path builds it from blocks: matrices allocated once at their exact size and filled by row group; presence installed directly as `PresenceCounts` (no dense u32 transient).
7. **Constructor.** The streamed path must not build the `Runner::new` initial weights that the import discards (for the shared brain, 2934² × 4 × 8 B ≈ 275 MB).
   - `Runner::new_for_import(cfg)` must either consume the RNG exactly as `Runner::new` does (draw and discard), or be shown by the equivalence harness to leave identical state after `finish_import`.
   - The harness is #124's `examples/runner_equivalence.rs`.

### 3.5 JSON source: single-pass scan and transcode

- **The pass.** One pass with a `serde` `DeserializeSeed` over `BufReader<File>`, generalising #124's `SnapshotPresenceMetadata` visitor:
  - each matrix's `rows`/`cols` fix G;
  - `data` elements fill row-group buffers that are flushed as blocks to the container writer;
  - `runtime_state` per-cell vectors are split by population sizes from the matrix shapes;
  - `net` and `connectome_labels` are captured as `serde_json::Value` (small) and put through the same backfill and `migrate_legacy_import` (`main.rs:1306`) as the classic decode;
  - the skeleton and manifest are written last.
- **Non-Rust key orders.** If `data` precedes `cols` (third-party writers), its values are spilled as raw f64 to a temp file and re-blocked; memory stays bounded. Rust-written snapshots serialise in struct order (`runner.rs:508-540`), so they never spill.
- **Output and caching.**
  - The container goes beside the JSON, or under `NM_CHECKPOINT_CACHE_DIR`.
  - It is keyed by (dev, inode, size, mtime_ns), and the JSON's SHA-256 is computed during the pass.
  - The web UI publishes by rename (new inode), so a stale cache is never reused; an open fd keeps the old inode consistent for the duration of the pass.
- **Costs.** The JSON is read once, the container (≈ 0.37-0.9 GB, §9) written once, and every later load reads the container.
- **Read-only stores.** If the loader cannot write anywhere, the load fails with an explicit error; there is no in-memory fallback.
  - A scan-only mode (manifest without output, for placement previews) uses the same visitor and keeps O(rows) counters.

### 3.6 Transforms the orchestrator applies today

| Today | Streamed load |
|---|---|
| Deployment rewritten into the snapshot (`payload_with_updated_deployment`, 1770) | Deployment is control-plane metadata, already excluded from the biology fingerprint (6197-6205). It is never written into checkpoints and lives in `NetworkStatus`. |
| Config merged into the snapshot before distribution (`snapshot_with_network_config`, 2495; used at 11133) | The plan carries a bounded `net_override`, which receivers substitute into the skeleton **before** `finish_import`, as the classic merge does |
| Startup I/O alignment (`align_startup_snapshot_io`, `main.rs:1390`) | Pre-M4: the plan carries the target I/O contract, and receivers run the identical alignment after import (seeds `seed ^ 0x5345_4E53_4F52_5901` and `^ 0x4F55_5450_5554_0001`, `main.rs:1501-1505`). Post-M4: open (§14, O2). |

### 3.7 Rolling-upgrade compatibility

| Orchestrator | Worker | Behaviour |
|---|---|---|
| old (0.1.67) | old | Today's behaviour. |
| old | new | The new worker's capability fields are ignored, and it receives classic `LoadNetwork`. PR 1 makes the new worker spool a by-reference payload to local disk (`monitor::check_disk_for_write`) and decode from the file (`decode_snapshot_from_reader_with_profile_backfill` over `BufReader<File>`), so the payload never sits in RAM. The FNV fingerprint is computed incrementally, since the total length is known. |
| new | old | Old workers advertise no `checkpoint_capability`. Any network with an old host stays on the legacy path, with the orchestrator holding the payload (legacy code kept until every host is upgraded). New command types are **never** sent to old workers: an old worker maps an unknown `CommandType` to `Stop` (`distributed.rs:11727`), and a `LOAD_NETWORK` with an empty payload creates a default network when the network is new (12108-12112). |
| new | new | Streamed load when `NM_STREAMED_LOAD=1` and every host of the network advertises format major 1. |

- **Files.** JSON stays the canonical persisted artifact throughout the rollout. The web UI still writes it, new releases additionally cache containers, and old releases never see containers. The streaming assembler reproduces `export_network_json` byte for byte (T3), so files written by new releases remain readable by old ones.
- **Rollback.** Unset the flag, or reinstall the package. Owner-written shard checkpoints need `aarnn-ckpt export-json` before a downgrade (runbook item).

---

## 4. Placement before load

**Per row group (the planning unit)**, the manifest provides:
- cells;
- **resident bytes after import**, per encoding (dense, CSR, presence, per-cell, morphology);
- incoming `nnz` per matrix, which drives synaptic work;
- morphology segment and synapse counts;
- graded-cell count (membrane traffic);
- fan-in `sources`, the input to cut cost and routes;
- a spatial summary (centroid, bbox, dominant region label).

The spatial summary feeds `area_layer_units` / `NeuralUnit` (`src/hierarchical_sharding.rs:37-54`) and replaces the full decode in `placement_units_from_payload` (`distributed.rs:2013-2034`). Network totals are per population.

**Node side:**
- `Resources.memory_limit_bytes` and `memory_headroom_bytes` (proto 419-420);
- M0's measured per-network bytes (`NetworkResources` field 5, reserved for M0);
- the ExecPlan's S_live = (12 GB − reserve − O) / (1 + R) / (1 + T).

**Getting the sizes without a whole-network decode:**
- From a container: footer and manifest only, O(row groups).
- From JSON: the transcode pass (§3.5), or the scan-only mode with O(rows) memory.

`estimate_runner_memory` (#124, ±11 %) remains a cross-check for configs without a checkpoint; it is not the source of truth.

**Rule.** A node accepts an owner shard S_o and a replica shard S_r with (S_o + S_r) × 1.1 + O ≤ 12 GB − 1 GiB. The orchestrator checks this before issuing the session, and the receiver re-checks it in step 6.

---

## 5. Checkpoints the other way

**Owner directive (11 Dec 2026): every running network is backed up centrally and periodically.** Each running AARNN network (the shared brain, tenant networks, embodied fleet networks such as `nao_0`) must have a periodic central backup, taken from the owners' live state and streamed from the remote owner nodes to the loader/store node, so that a network restart always restores from a recent central copy. Therefore:

- The store-node sink in 5.1 is **mandatory** for every running network, not optional; local disk and replica sinks are accelerators.
- The backup reflects the **owners'** state, including growth and pruning since the last cut. A backup is never taken from a stale copy: after M1, copies are not stepped, so a copy-based backup would freeze.
- Cadence has a wall-clock ceiling per network (default: at most 10 minutes of simulated progress or 15 minutes of wall time, whichever comes first, tunable per network) so the worst-case loss on restart is bounded and reported in heartbeats (`last_central_backup_age`).
- Retention on the store: the latest complete cluster manifest plus a rolling set of older generations; the offline copies in `/srv/aarnn-offline-backups` continue from these.
- Restore precedence on a network restart: the latest **complete** central cluster manifest. A node's local shard checkpoint is used only when its digest matches that manifest's entry; a partially published cut is never restored.
- A network whose central backup is older than its ceiling raises an alert rather than silently continuing.

**Owner directive (11 Dec 2026): saving must scale to a whole-brain network.** "This must ensure a path whereby in the future with a larger neural network spread across many nodes that an 86 billion neuron network could still manage to be saved without a single node having to attempt to retain the whole network in its memory to save it." At about 2-7 thousand synapses per neuron and about 16 B per synapse, 86 × 10⁹ neurons is roughly 3-10 PB of state. So:

- **No node holds the whole network to save it**, neither an owner, a store node nor the orchestrator. Every component's memory is bounded by its own shard plus a fixed window, independent of network size.
- **Owners never clone a shard to save it.** They encode blocks straight from the live runner through a bounded window (5.1). The pause is bounded by the window and the consistent cut, not by shard size. Today's `snapshot()` plus pretty JSON per node is acceptable only as an interim tool at today's sizes.
- **The central backup is logically central and physically sharded.** Each network and cut has one cluster manifest (the catalog, O(row groups), kilobytes to megabytes). The blocks themselves go to one or more store nodes chosen by capacity. Today that is cpu-b alone; the interfaces must allow many.
- **Checkpoints are incremental.** Only blocks whose content hash changed since the last published cut are written, so periodic backup cost scales with change, not size.
- **Restore is the reverse streaming load** (section 2), per shard, from whichever store nodes hold the blocks.
- **Whole-network single-file export is optional and derived** (5.3 assembler, streamed). Backup and restore never require it.

**Owner directive (11 Dec 2026): restore onto the nodes available at that time.** "The number of nodes may grow/shrink fail/maintenance/available so do not expect to be able to restore the neural network to exactly the same node, instead the neural network must restore to nodes that are actually available at that time." So:

- **Backups are node-independent.** Blocks are addressed by network, cut, shard or row group and block, with stable neuron IDs (spec 13.1). A node id appears only as provenance.
- **Restore re-plans placement.** It uses the manifest sizes against the nodes available at restore time (section 4: capacity, memory budget, latency, placement order) and can re-partition: a saved shard may be split across several nodes, or several merged onto one. The result is identical to the saved state, bit-identical where deterministic.
- **A restarted, failed or drained owner's shard is restored to whichever node the planner picks.** The original machine, when it rejoins, takes whatever it is then assigned.
- **The store follows the same rule.** Blocks are replicated or erasure-coded across store nodes, so losing or draining one store node loses no backup, and restore reads from whichever store nodes are available.
- **Tests:** restore onto fewer nodes, more nodes, and a node set disjoint from the one saved; kill a store node holding blocks; drain a node mid-run and confirm its shard continues elsewhere from the latest cut.

### 5.1 Owner shard checkpoints

- **Trigger.** The orchestrator picks a cut epoch E and tick T, reusing the consistent-cut machinery: `cut_epoch`, `ParticipantReport`, `ChannelMarker` (`distributed.rs:2804-2847`, `NM_CONSISTENT_CUT_ROOT`).
- **Capture.** At T each owner pauses its step loop and encodes its blocks **directly from the live runner**, with no `snapshot()` clone, plus its `CHANNEL` block. It streams them through a bounded window to its sinks, then resumes.
- **Sinks**, fed in one encode pass:
  - local disk (`NM_SHARD_CHECKPOINT_DIR`), for local restore;
  - its warm replica, to refresh it, which is M1's "refreshed from checkpoints";
  - a store node's loader agent, for the cold copy.
- **Pause** = shard bytes / slowest sink rate, e.g. 46 MB at 117 MB/s ≈ 0.4 s, but 4.8 GB ≈ 41 s.
  - Cadence follows spec 14.4: ticks, wall time, bytes, pre-migration.
  - Incremental checkpoints, which write only blocks whose content hash changed, are optional.
  - Spec 14.5 allows only "bounded per-shard snapshot mechanics" to pause; M6 reports the measured pause.
- **Global state** (neuromodulator levels and other skeleton scalars, each computed per host today) is written authoritatively by the output-stage owner. Post-M4 these become explicit global fields (spec 6.5).

### 5.2 Publication

Each owner returns a `ShardCheckpointManifest` (block entries, digests, cut evidence; KB to MB) to the orchestrator. The orchestrator publishes the cluster manifest atomically once every shard has reported (spec 14.3; `cluster_snapshot.rs` and `durability.rs` stores) and never reads blocks.

### 5.3 Whole-network export (UI, web UI, downgrade)

- **Assembler.** It implements `Serialize` for a `Snapshot`-shaped view whose large fields are `collect_seq` over block iterators.
  - Field order and the pretty format match `serde_json::to_string_pretty(&Snapshot)` (`runner.rs:7989-7993`), so the output is byte-identical (T3) when built with the writer's features (the manifest records them).
  - Input: a cluster manifest (blocks pulled with `FetchBlocks` from owners or the store) or a container.
  - Output: a file (atomic rename) or `StreamNetworkSnapshot` frames.
  - Memory: one block per matrix in flight.
- **UI framing.** `NetworkSnapshotTransferMetadata` needs size and SHA-256 up front (`snapshot_transfer.rs:42-55`).
  - New clients set `accept_trailing_digest` and receive `size_unknown` plus a trailing digest.
  - For old clients the assembler runs twice over a frozen container: the first pass counts and hashes, the second sends.
- **Autosave.** "Whole pretty JSON every 10 steps" (774, 12950) becomes owner checkpoints at the cadence above. JSON autosave remains only for single-node workspaces until the web UI reads containers.

---

## 6. Failure handling

| Failure | Handling |
|---|---|
| Loader dies mid-stream | The orchestrator sees the heartbeat loss and picks another loader. The candidates are another node with store access, an owner holding a local checkpoint, or the shard's replica if it already has the blocks. It reissues the **same** session id and manifest digest. Each receiver's first ack carries its completed-block bitmap, and the new loader sends only the missing blocks and parts. |
| Receiver dies | Its staged state is lost. The orchestrator re-places the shard or waits for the restart; the new receiver gets the shard in full. With `NM_SHARD_SPOOL_DIR` set, verified blocks are also written to a local container as they arrive, and a restarted receiver resumes from the spool. This is off by default on SD-only nodes, where write speed (≈ 40-90 MB/s) is below line rate. |
| Corrupt or duplicated frame | The per-frame SHA-256 fails, the frame is NACKed (`DIGEST_MISMATCH`) and resent. Applying a frame is idempotent for a given (block, part, offset); a duplicate is acknowledged without applying. Three consecutive mismatches from one source mark the source bad. |
| Source changed | JSON: the fd is held open through the pass, and the manifest records the SHA-256. Container: the manifest digest is bound in the plan, and any mismatch fails the session. |
| Superseded plan | Frames carry the plan digest. A receiver given a new plan aborts the old session and frees staged state, the analogue of `FetchLoadPayload`'s `not_found` on a superseded fingerprint (13709-13714). |
| Orchestrator restart | Sessions are keyed by (network, manifest, plan) and are idempotent. The new orchestrator rebuilds progress from `HeartbeatRequest.load_sessions` and reissues. |
| Partial load | A shard never steps until import completes and its state digest is reported. The network never starts until every active shard reports the same manifest. |
| Version skew | Receivers refuse unknown format majors and unknown required block kinds (`FORMAT_UNSUPPORTED`). The orchestrator only selects receivers whose `format_versions` include the container's major. The writer's features are checked: a receiver lacking a required feature refuses, and the assembler warns when feature sets differ. |
| Integrity of the plan | mTLS node identity, using the existing `node_auth` checks (`attach_node_metadata`, `validate_causal_peer_metadata`) on the new service. A receiver accepts a stream only from the plan's `loader_node_id` (or its relay), with the plan received from the orchestrator. The loader may dial before the plan arrives; the receiver then returns `FAILED_PRECONDITION` and the loader retries with backoff. |
| Integrity hashes | SHA-256 (`sha2` is already a dependency, `Cargo.toml:42`; hardware-accelerated on A76 and x86). `StateDigest` (FNV, "not an authentication primitive", `src/deterministic.rs:588-592`) is not used for integrity. FNV and `DefaultHasher` load fingerprints remain only on the legacy path. |

---

## 7. Proto changes (all additive)

The new service lives beside `StableCheckpointTransfer` (proto 83-112), whose conventions it reuses: manifest first, per-frame digest, acks with progress, idempotent retransmission.

```proto
service ShardStateTransfer {
  rpc Describe(DescribeCheckpointRequest) returns (stream ManifestFrame);   // orchestrator -> loader
  rpc Load(stream ShardLoadFrame) returns (stream ShardLoadAck);            // loader/relay -> receiver
  rpc FetchBlocks(FetchBlocksRequest) returns (stream ShardLoadFrame);      // assembler/exporter pulls
}

message CheckpointRef { string uri = 1; string format = 2; uint64 size_bytes = 3;
  bytes content_sha256 = 4; bytes manifest_sha256 = 5; int64 mtime_ns = 6; }
message CheckpointCapability { uint32 schema_version = 1; repeated uint32 format_versions = 2;
  repeated string store_roots = 3; repeated CheckpointRef local_checkpoints = 4;
  bool can_scan_json = 5; bool can_receive = 6; uint64 loader_budget_bytes = 7;
  repeated string features = 8; }
message RowGroupRange { uint32 population = 1; uint32 first = 2; uint32 count = 3; }
message ShardRoute { uint32 population = 1; uint32 row_group = 2; repeated string consumer_node_ids = 3; }
message ShardAssignment { string node_id = 1; string role = 2; repeated uint32 layers = 3;
  repeated RowGroupRange owned = 4; repeated RowGroupRange halo = 5; bytes block_set_digest = 6;
  string relay_to_node_id = 7; uint64 expected_resident_bytes = 8; repeated ShardRoute routes = 9; }
message LoadSessionPlan { string session_id = 1; string network_id = 2; bytes manifest_sha256 = 3;
  bytes plan_digest = 4; uint64 topology_generation = 5; uint64 partition_generation = 6;
  string loader_node_id = 7; string loader_address = 8; repeated ShardAssignment assignments = 9;
  bytes net_override_json = 10; bytes io_contract_json = 11; CheckpointRef checkpoint = 12; }
message ShardLoadFrame { uint32 schema_version = 1; string session_id = 2; bytes plan_digest = 3;
  bytes pruned_manifest = 4;            // first frame only
  uint32 block_id = 5; uint32 part = 6; uint64 offset = 7; uint64 block_len = 8;
  bytes payload = 9;                    // <= 1 MiB (max 4 MiB)
  bytes payload_sha256 = 10; uint64 sequence = 11; bool block_final = 12; bool end_of_session = 13; }
message ShardLoadAck { string session_id = 1; uint64 applied_through_sequence = 2; uint32 credits = 3;
  bytes completed_block_bitmap = 4; string error_code = 5; string error = 6;
  bool imported = 7; bytes state_digest = 8; }
message LoadSessionProgress { string session_id = 1; string role = 2; uint64 bytes_done = 3;
  uint64 bytes_total = 4; bytes completed_block_bitmap = 5; string state = 6; }
```

Fields added to existing messages:

| Message | Additions |
|---|---|
| `NetworkCommand.CommandType` | `LOAD_SHARD_SESSION = 8`, `SERVE_CHECKPOINT = 9`, `WRITE_SHARD_CHECKPOINT = 10` |
| `NetworkCommand` | `LoadSessionPlan load_session = 11; CheckpointOrder checkpoint_order = 12;` (field 8 is unused; avoid it) |
| `JoinRequest` | `CheckpointCapability checkpoint_capability = 7;` |
| `HeartbeatRequest` | `CheckpointCapability checkpoint_capability = 8; repeated LoadSessionProgress load_sessions = 9;` |
| `NetworkResources` | 5 reserved for M0 bytes; `bytes loaded_manifest_sha256 = 6; bytes loaded_plan_digest = 7; bytes state_digest = 8;` |
| `NetworkStatus` | `CheckpointRef checkpoint = 20;` |
| `NetworkPeerList` | `map<string, ShardLocation> shard_directory = 4;` (3 is M5's `peer_layers`) |
| `Resources` | `uint64 load_in_bytes_total = 59; uint64 load_out_bytes_total = 60;` (57-58 are M5's) |
| `NetworkSnapshotRequest` | `bool accept_trailing_digest = 3;` |
| `NetworkSnapshotTransferMetadata` | `bool size_unknown = 13;` |
| `NetworkSnapshotChunk` | `bytes trailing_snapshot_sha256 = 8;` |

Old peers ignore the new fields, and old servers answer the new service with `UNIMPLEMENTED`.

---

## 8. Memory bounds per node

| Node | Bound | Notes |
|---|---|---|
| Receiver | live shard + credit window (≤ 16 MiB) + one block of decode scratch (≤ 4 MiB) + `finish_import` transients; **target ≤ 1.10 × live** | Exact-size allocation from the manifest (no doubling growth), sparse presence installed directly, no `Runner::new` weights, no payload text, no decoded `Snapshot` of the weights. `finish_import` (morphology rebuild when not persisted, `apply_import_topology_sparse_rewiring` for state-less imports) is the measured risk (O1). |
| Loader | `NM_LOADER_BUDGET_BYTES` (default 256 MiB) + JSON scan state (row-group buffers ≤ 64 MiB, O(populations)) | Independent of network size. A worker acting as loader counts this inside its 1 GiB reserve, or the role runs as a separate agent. |
| Orchestrator | manifests + sessions: shared brain ≈ 3 k block entries ≈ 0.5 MB; 20 M neurons at G = 1024 ≈ 200 k entries ≈ 15-30 MB | O(row groups), independent of synapse count and payload size. No payload, no decode. |
| Exporter (owner) | live + encode window (≤ 16 MiB per sink) | Pause instead of a clone. |
| Assembler | one block per matrix plus the serde writer buffer (≈ 64 MiB) | |

---

## 9. Expected load time over 1 GbE

**Assumptions:**
- B = 117 MB/s TCP goodput per direction per node, full duplex; capped at 58 MB/s on a rejoin into a running cluster.
- Shared-brain container sizes:
  - dense weights (#124 state): 0.70 GB weights + ≈ 0.17 GB presence + ≈ 0.04 GB biology ≈ **0.9 GB**;
  - after full M2 sparse storage: 20.81 M × 16 B + 0.04 GB ≈ **0.37 GB**.
- JSON transcode rate P is unmeasured. A metadata-only pass ran at ≈ 90 MB/s on a laptop (404 MB in 4.6 s, shared-brain-output-silence.md:570-574). Assume P ≈ 60-90 MB/s on x86 and about half that on an A76.

| Scenario | Bytes on the bottleneck link | Transfer time |
|---|---|---|
| Today: 6 workers fetch a 647 MB payload by reference | 3.9 GB, orchestrator egress | 33 s, plus a per-worker decode and import (minutes) |
| Today: 6 workers preload 2.6 GB over NFS | 15.6 GB, cpu-b egress | 133 s |
| Pre-M4, 6 full-copy hosts, 0.9 GB container, direct | 5.4 GB, loader egress | 46 s |
| Pre-M4, same, relay chain loader → h1 → … → h6 | 0.9 GB | ≈ 8 s + (H − 1) × ~10 ms |
| Post-M4, R = 1, 0.37 GB, direct | 0.74 GB | 6.3 s |
| Post-M4, R = 1, owner → replica relay | 0.37 GB | 3.2 s |
| JSON first load (one time per file) | read 2.6 GB (22 s over NFS; parse-bound locally on cpu-b) and parse at P | ≈ 30-45 s on x86, ≈ 60-90 s on an A76; later loads read the cached container |

**Post-M4 per-node figures** (0.37 GB, R = 1, single loader, direct):

| N | Shard per node | Ingress per node | Transfer | Total with import (≈ 1-2 s) and setup |
|---|---|---|---|---|
| 8 | 46 MB | 92 MB | 6.3 s | ≈ 9 s |
| 16 | 23 MB | 46 MB | 6.3 s | ≈ 9 s |
| 64 | 5.8 MB | 12 MB | 6.3 s | ≈ 9 s |
| 128 | 2.9 MB | 5.8 MB | 6.3 s (16 concurrent streams, swept) | ≈ 10 s |

**Model:** T ≈ T_describe + max(S·(1 + R)/(L·B), S_read/B_store) + T_import(max shard) + setup, where L is the number of loaders.

- The time is flat in N and bound by the loaders' egress.
- At the V2 scale (≈ 20 GB live) only containers exist:
  - one loader: 2 × 20 GB / 117 MB/s ≈ 340 s direct, 170 s with relay;
  - L loaders: divide by L;
  - local restore from each owner's own shard checkpoint is fully parallel: 4.8 GB / 400 MB/s NVMe ≈ 12 s, or / 80 MB/s SD ≈ 60 s.

---

## 10. Tests and acceptance

**Bit-identity.** Use #124's `examples/runner_equivalence.rs` and `scripts/qa/runner_equivalence.sh` with `NM_MORPHO_ASYNC=0`. Each test checks digests of:
- spikes per step;
- membrane state and every weight;
- the snapshot bytes;
- structural events (births, removals, morphology synapse counts).

Fixtures:
- the shared-brain copy (≥ 200 steps, with births and morphology events);
- a small growth-plus-pruning network (≥ 3000 steps);
- edge cases:
  - `-0.0`, NaN and subnormal weights;
  - empty and zero-row matrices;
  - data-before-cols JSON;
  - an old-schema snapshot (backfill);
  - `io_channels_are_biological`;
  - output gain floor;
  - Izh (`u_h`) and LIF (`refr_h`) models;
  - gap junctions;
  - persisted and rebuilt morphology;
  - the point-only reconstruction budget path.

| ID | Test |
|---|---|
| T1 | JSON file → classic `import_snapshot` **equals** JSON → transcode → streamed load (in-process loopback gRPC). Equal immediately (state digest) and after N steps. |
| T2 | Runner R at tick t → owner container → streamed load → R′: the digest equals R's and the trajectories are identical. This is exact, stronger than a JSON round trip. |
| T3 | Assembler JSON from a container **byte-equals** `export_network_json()` of the same runner (same build features). |
| T4 | Pre-M4 layer path: a streamed full copy to H hosts equals classic `LoadNetwork` on every host, and the distributed run's hashes over N steps match broadcast/M5. |
| T5 | Post-M4: an N-shard streamed load equals the single-node classic load bit for bit where deterministic, or within the phase 2 tolerance (ExecPlan V3). |
| T6 | Owner checkpoints at a cut, then reload: same hashes as continuing without the checkpoint. |

**Fault tests:**
- kill the loader at 10, 50 and 90 %;
- kill a receiver, with and without spool;
- bit-flip a frame;
- truncated and replaced source;
- manifest digest mismatch;
- superseded plan;
- orchestrator restart mid-session;
- the version matrix of §3.7 on the shared brain (old/new in both directions).

**Memory tests:**
- counting allocator (#124 `examples/mem_audit.rs`) on receiver import;
- loader peak on the 2.6 GB file and on a 4× synthetic;
- orchestrator RSS at network sizes 1×, 4× and 8×.

**Acceptance (M3):**
- A1. With only the loader mounting the store, the shared brain loads on an isolated cluster (`NM_DISCOVERY_DISABLE_DEFAULTS=1`), and no other process opens the file (unmounted elsewhere).
- A2. Orchestrator RSS grows by ≤ 64 MiB during the load, the same at 1×, 4× and 8× network size.
- A3. Each receiver's cgroup `memory.peak` ≤ 1.10 × its steady live bytes after the load. Loader peak ≤ budget + O.
- A4. T1-T6 pass. T5 waits for M4.
- A5. Shared-brain load from a container ≤ S·(1 + R)/B + 10 s; from JSON ≤ that + the measured scan time. Report both.
- A6. Faults resume with at most one block-set retransmission per affected receiver, and no partially loaded shard ever steps.
- A7. The version matrix passes.
- A8. Export: the shared brain's JSON is assembled with peak ≤ the assembler budget, and owner checkpoint pause times are reported.

---

## 11. Measurement plan

**12 GB-capped emulated node** (M6 harness, on a cpu-x host within its budget; binaries copied in, no builds there):

- Run each node in its own cgroup and network namespace:

  ```
  systemd-run --scope -p MemoryHigh=12G -p MemoryMax=13G -p MemorySwapMax=0 -p CPUQuota=400%
  ```

  with a veth plus `tc qdisc ... tbf rate 1gbit burst 256kb latency 50ms`, and netem at 0.1-0.2 ms RTT.
- Topology: an isolated orchestrator, one loader (separate scope, 512 MiB cap), 2 full-size receivers, and ratio-scaled receivers for N up to 128.
- Sample at 10 Hz:
  - cgroup `memory.current`, `memory.peak` and `memory.stat` (anon, file);
  - `smaps_rollup`;
  - `cpu.stat`;
  - new load byte counters and `ip -s link`.
- Phase timestamps (`[load] describe|place|stream|import|ready`).
- Three repetitions, reporting median and max. Include the orchestrator-RSS sweep and the owner checkpoint pause.

**pi-3** (Raspberry Pi CM5, 8 GB, 4 KB pages, A76), with the cap scaled to `MemoryHigh=6G`:

1. Microbenchmarks:
   - `serde_json` scan and transcode throughput (`IgnoredAny`, and full f64) on a 256 MB slice;
   - container block decode plus SHA-256 throughput;
   - tonic receive at 1 GbE with `tls-ring` on and off.
2. End to end: receive a ≈ 2 GB shard from a cpu-x loader over the real link, checking peak ≤ 1.10 × live, and record import and `finish_import` time per GB.
3. Record `getconf PAGESIZE` (pi-3 runs 4 KB pages). Repeat on a CM5 slot booted with a 16 KB-page kernel (the Pi OS default), for example pi-1 (16 GB) once its changed ssh host key is confirmed: RSS granularity and lazily zeroed matrices behave differently with 16 KB pages.

Keep the load light (one job, nice and ionice), as pi-3 is shared.

---

## 12. Implementation steps (PR-sized, in order)

| # | PR | Depends on |
|---|---|---|
| 1 | **Spool-to-disk legacy fetch.** `FetchLoadPayload` streams to a local temp file with an incremental FNV check, and the worker decodes from the file. Quick win for the old-orchestrator case. | none |
| 2 | **Container module** (`src/shard_checkpoint/`): writer and reader, footer, manifest, block kinds, SHA-256, MessagePack skeleton (`rmp-serde`, struct as map; license review); round-trip and fuzz tests. | none |
| 3 | **Runner block codec**: `ImportParts`, `install_parts` + `finish_import` split, `new_for_import`, an encoder from the live runner with no clone; tests T2 and the receiver memory test. | 2, #124 (`PresenceCounts`) |
| 4 | **JSON transcoder and CLI** `aarnn-ckpt scan|transcode|verify|diff|export-json`; container cache; test T1. | 2, 3 |
| 5 | **Streaming assembler**: test T3; single-node autosave and UI export from blocks; trailing-digest snapshot framing. | 3 |
| 6 | **`ShardStateTransfer` data plane**: Load, Describe and FetchBlocks; credits, resume bitmap, relay, auth; loopback and fault tests. | 2 |
| 7 | **Control plane** behind `NM_STREAMED_LOAD`:<br>- capabilities;<br>- `CheckpointRef` replaces held payloads;<br>- loader choice;<br>- sessions and readiness barrier;<br>- manifest-based placement units;<br>- `config_json` kept bounded.<br>Pre-M4 full-copy sessions for the layer path; tests T4 and the version matrix. | 4, 6; M1 recommended (bounds H) |
| 8 | **Owner shard checkpoints** at a cut; cluster manifest publication; local restore; replica refresh; test T6. | 3, 6, 7; M1 (owner and replica roles) |
| 9 | **Sub-layer sessions**: per-shard block sets, halo, manifest-derived routes, shard directory, owner → replica relay; test T5. | M4, M5 |
| 10 | **M6 measurements and report** (§11). | 7-9 |

**Dependencies on other milestones:**
- **M1** bounds hosts per shard (H ≤ 2 per layer shard pre-M4) and defines who is the active owner and who is the quiescent replica.
- **M2** fixes block encodings (sparse presence and weights), the bit-identity harness, `release_free_heap`, and the estimate used as a cross-check.
- **M4** is needed for shard-only delivery and for growth through topology transactions after the load.
- **M5** supplies route semantics (consumers) and the `peer_layers` roles.
- **M0** provides heartbeat bytes to verify resident sizes against manifests.

---

## 13. Alternatives considered

- **Orchestrator proxies chunks.** Rejected: it puts the orchestrator back in the data path, makes its link the bottleneck and requires it to access the store.
- **Each node range-reads its own bytes from the shared store.** Rejected: it contradicts the directive (remote nodes without the store), and JSON is not range-addressable.
- **Receiver pull instead of loader push.** Push with credits gives the loader one sequential sweep of the source and mirrors `StableCheckpointTransfer`. Pull is kept for the assembler (`FetchBlocks`).
- **bincode or postcard for the skeleton.** Rejected: neither is self-describing, so serde defaults cannot provide schema evolution. CBOR (ciborium) is the alternative to MessagePack, but its float shrinking canonicalises NaN payloads.
- **Fork-based copy-on-write export.** Rejected: forking a multi-threaded tokio process is hazardous, and with plasticity writing weights every step plus 16 KB pages, copy-on-write can approach a 2× peak.
- **Block compression.** Deferred: f64 weights compress poorly and the link, not the CPU, is the bottleneck. The `codec` field is reserved.
- **Enabling serde_json `float_roundtrip`.** Rejected: it would change every existing JSON load (§3.4).

## 14. Open questions

- **O1.** `finish_import` transients on the shared brain and on raw-connectome first imports. If they exceed +10 %, perform first imports of raw connectomes once on a full-size node and checkpoint.
- **O2.** Partition-invariant startup I/O resize and point-only reconstruction under M4.
- **O3.** Replica refresh: owner-checkpoint pause versus phase 6 WAL shipping, at 4.8 GB shards.
- **O4.** Loader agent on cpu-b, given its 2 Dec hard lock: one core, ionice idle, an egress cap, and placement of the agent itself.
- **O5.** Whether row-group routes are fine enough for M5's savings at sub-layer scale, or per-cell consumer bitmaps are needed (computed by receivers after import and sent as route deltas).
- **O6.** Measured P on x86 and A76, which sets the JSON first-load time.

## Critical files for implementation

- `src/distributed.rs`:
  - `HeldNetworkPayload` and `NetworkSnapshots` (1621-1733);
  - `pending_load_delivery` (682);
  - placement and commands (10895-11640, 2013);
  - `fetch_load_payload` (13674);
  - `resolve_load_by_reference` and `handle_command` (11675-12175);
  - `update_network` (13959);
  - export and autosave (2737, 859, 12950);
  - cluster snapshot (14626).
- `src/runner.rs`:
  - `Snapshot` (508);
  - metadata decode (657-840);
  - `snapshot`, `export_network_json` (7953-7993);
  - `import_snapshot` (8591-8960);
  - `install_shard_rows` (27687).
- `src/main.rs`:
  - startup loading (1272-1330, 1390-1517, 1587-1771, 3597-3689);
  - worker preload (4703-5014);
  - command task (5509-5544).
- `proto/distributed.proto`, plus `src/load_payload.rs`, `src/snapshot_transfer.rs` and `src/checkpoint_transfer.rs` (framing and manifest precedent).
- `src/neuron_shard.rs`: skeleton and binary row transfer (651-720, 769-900), and `src/hierarchical_sharding.rs` (`NeuralUnit`, 37-54).
