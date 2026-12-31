# Show a viable AARNN network across hundreds of Raspberry Pi 5 nodes

This ExecPlan is a living document maintained under `.agent/PLANS.md`.

## Purpose and observable outcome

The owner's target (10 Dec 2026): show that even if the cluster consisted only of hundreds of Raspberry Pi 5 16 GB systems, AARNN could still run a viable neural network across them.

At completion we can run one AARNN network whose state is larger than any single Pi 5 could hold. It is split into shards across emulated Pi 5 nodes (and some real boards), with the full biology kept. The report gives measured memory, traffic, step time and function results for 8 up to at least 128 nodes, with a validated model that extrapolates to several hundred.

"Viable" is defined by the acceptance criteria V1-V7 below. They are fixed now, before any data, so the result cannot be tuned to pass.

The scaling must come from distribution, never from simplifying the model (see the Decision Log, D1).

## Specification authority and traceability

- `docs/specifications/distributed-whole-brain-emulator-v1.1.md` remains the authority for ownership, causality and durability.
- This plan adds no new protocol. It sets a resource envelope (the Pi 5 node) and acceptance criteria, and orders work already specified in:
  - `phase-02-superdense-executor.md` (event execution),
  - `phase-03-partitioning-and-scc.md` (virtual shards, routes, topology transactions),
  - `phase-04-distributed-data-plane.md` (routed causal delivery),
  - `phase-06-durability-and-recovery.md` (one warm replica, checkpoints, migration),
  - `intelligent-sharding-and-network-migration.md` (byte-aware placement).
- Where those plans and the production path disagree, the gap is listed under Repository orientation and closed by a milestone here.

## Prerequisites and phase boundary

- Production shape today: the layer-sharded `distributed.rs` path, with the orchestrator on cpu-f and native workers on cpu-a, cpu-c to cpu-e, gpu-a and gpu-b.
- Prerequisites already met:
  - the 10 Dec memory audit;
  - swarmhpc #380 (gpu-b cap);
  - swarmhpc #381 (`MALLOC_ARENA_MAX=2`, rolled out to all six native nodes on 10 Dec 23:10-23:49 UTC);
  - aarnn_rust #120 (the pacer resumes a paused network; merged, not yet released).
- This plan ends when V1-V7 are reported. Making the sharded path the production default is a separate rollout decision for the owner.

## Scope

- **Per-node budget.** Use the Pi 5 16 GB as the reference node, and model and enforce its budget in planning.
- **Copy discipline.** Each shard has one active owner plus at most one warm replica, and the orchestrator applies the copy count at runtime.
- **Compact state.** State representation, with no behaviour change:
  - sparse route maps;
  - sparse connection presence;
  - sparse storage for low-density synapse blocks;
  - an honest byte estimate.
- **Streaming state.** Chunked binary shard checkpoints and streaming loads. Transient memory is bounded, and the orchestrator handles manifests, not decoded networks.
- **Full-biology shards.** Sub-layer shards with growth, morphology, plasticity and neuromodulation enabled.
- **Routed spikes.** Spikes go only to the shards that own their targets, batched per destination, with per-node traffic accounting.
- **Proof harness.** A Pi 5 emulation harness (memory, CPU and network shaped), proof runs, and a model calibrated on real A76 hardware.

## Non-goals

- No reduction of model depth, neuron count or kernels to fit a Pi. If a network does not fit, it gets more nodes.
- No new spike protocol: phase 4 owns delivery semantics.
- No production cutover of the sharded path in this plan.
- No GPU or FPAA dependency on Pi nodes. FPAA leasing stays optional, through the existing pool.

## Repository orientation

What the 10 Dec measurements show (production release 388aa55, three networks: shared brain 10,121 neurons, `tenant-aarnn` 8,025, `drosophila_banc_0` 7,686):

1. **Every node holds every network.**
   - With `deployment.desired_shards = 0`, every healthy node is a target: `src/deployment.rs` ~285-305 and `limit_target_nodes_for_deployment` ~4424-4499 in `src/distributed.rs`.
   - Warm compatibility copies are added on all other workers (~4359-4401).
   - Previously healthy nodes are re-added (~11259-11282), so a running set never shrinks without re-placement or an orchestrator restart.
   - Before the 10 Dec restart, native workers held 8.6-19.05 GiB each (about 78 GiB in total) for about 26k neurons.
2. **Warm copies are stepped.** gpu-b owned no active neurons but took a 306 ms median `Runner::step` (three networks).
3. **Each full copy is mostly dense bookkeeping.** For the shared brain (hidden layers [2934, 6276], 20.81 M synapses, 85.1 M dense cells), the live `Runner` is 1.65 GiB, about 20 B per cell:

   | Component | Size | Share |
   |---|---|---|
   | `syn_rec/fwd/bwd_map`: dense `Vec<Vec<usize>>`, `src/runner.rs` ~1984; serves 48 morphology synapses | 648 MiB | 39 % |
   | `w_hh_rec/fwd/bwd`: dense f64; recurrent density 0.2-3.5 %, forward 45 %, backward 60 % | 649 MiB | 39 % |
   | `conn_presence_*`: dense u32, scanned every step (`Runner::step/connection_presence_rows`, ~1 ms on cpu-c) | 324 MiB | 20 % |
   | Biology | ~30 MiB | ~2 % |

4. **Transients dwarf the live state.**
   - Import peaks at about 55 B/cell (about 4.7 GB for the shared brain).
   - Export peaks at about 62 B/cell: a `snapshot()` clone plus about 2.4 GB of pretty JSON.
   - `estimate_runner_bytes` (`src/runner.rs:738`) is unreliable in both directions. The 10 Dec audit found it about 59 % low. A counting-allocator measurement on the 2.6 GB JSON snapshot found its steady estimate 336 % high (10.3 GiB against 2.4 GiB live), because it scales with payload bytes. The planner therefore cannot budget bytes.
5. **The allocator retained freed memory.**
   - gpu-b had 226 glibc arena heaps; about 8 of its ~12 GiB anonymous memory was freed but retained, and `malloc_trim(0)` returned it.
   - Fixed operationally on 10 Dec by `MALLOC_ARENA_MAX=2`. Right after the rolling restart each node held 1.75-2.10 GiB anonymous memory; the settled value is being measured (see Progress).
6. **Spikes are broadcast.**
   - Each step, every owner sends a `SpikeBatch` per owned layer to every peer hosting that network (`spike_targets_for_network` in `src/distributed.rs`).
   - Layers with graded cells add 8 B per neuron per step of membrane voltage (`layer_boundary_carries_membrane`).
   - Per-node traffic therefore grows with the number of hosting nodes.
7. **Partitioning stops at whole layers whenever the biology is on.**
   - The shard unit is a whole layer, and the shared brain has three execution layers.
   - Row partitioning (`install_shard_rows`) is blocked by `partition_storage_blocker` (`src/runner.rs:27603`) when growth, morphology, plasticity or OpenCL is on, as in every production network.
   - The superdense executor of phase 2 runs a reference kernel, not the AARNN biology.
8. **Synaptic input is event-driven per post-synaptic neuron.**
   - `Runner::step/i_h0/accum` (`src/runner.rs` ~14549) loops over each post-synaptic neuron's active presynaptic cells (or its sparse receive list when morphology is on) and reads weights from the dense matrices.
   - Its cost scales with (post neurons × active pre), not with all cells. Weight lookups are strided, which is costly on a small cache.
9. **Allocator.** No custom global allocator, so glibc malloc is used. This works on the Pi 5's 16 KB-page kernel. Do not adopt an allocator built for a fixed page size (for example jemalloc built for 4 KB or 64 KB pages) without a 16 KB build.

## Architecture and safety constraints

### The reference node

| Resource | Raspberry Pi 5 16 GB | Budget used in planning |
|---|---|---|
| Memory | 16 GB LPDDR4X | 12 GB for the AARNN worker (cgroup `MemoryHigh`), 1 GiB pacer reserve inside it |
| CPU | 4x Cortex-A76, 2.4 GHz | 4 worker threads; no GPU |
| Network | 1 GbE | 50 % of line rate (~58 MB/s) at steady state |
| Pages | 16 KB kernel default | glibc malloc only |

### Memory model per node

The usable live primary state per node is:

    S_live = (12 GB - reserve 1 GiB - runtime overhead O) / (1 + replica factor R) / (1 + transient factor T)

- The targets are R = 1 (one warm replica, phase 6) and T ≤ 0.1 (streaming import and export).
- O is unknown: measure it as the RSS of an idle worker. With O ≈ 0.3 GB this gives about 4.8 GB per node.
- Today R equals the number of nodes minus 1, and T is about 2-3. Under that regime no node count makes the shared brain fit a 12 GB node with headroom, which is what V1 checks.

The per-element cost after M2 is an estimate, to be replaced by measurement:
- about 16 B per synapse (f64 weight, u32 presynaptic index, u32 birth step) in sparse blocks;
- 8 B per cell in blocks dense enough that sparse storage does not pay (above about 50 % density);
- about 3.4 KB per neuron of biology state (shared brain: about 30 MiB for about 9.2 k neurons).

For the shared brain's mix (about 2.26 k synapses per neuron) that is about 40 KB per neuron, roughly 0.35-0.4 GB per copy against 1.65 GiB today. A node at about 4.8 GB live would hold about 120 k such neurons (about 280 M synapses), so a few hundred nodes are memory-capable of tens of millions of neurons. Compute binds first; see below.

### Compute model

- Event work per simulated second is n × r × f per node, where:
  - n is neurons per node;
  - r is the mean rate in simulated Hz;
  - f is the synapses per neuron touched per spike.
- Add the per-neuron biology update for each step.
- Measure the per-core synaptic-event rate E and the per-neuron step cost on an A76 (a real Pi 5 or another A76 board) and on the cpu-x hosts. The cpu-x hosts then give a calibrated stand-in.
- The real-time factor achievable per node is min(4E / (n·r·f), per-neuron step budget).
- The shared brain is far from real time even on cpu-c today. V4 is therefore a weak-scaling criterion against a single-node reference, not an absolute real-time claim.

### Traffic model

- Outbound bytes per node per wall second are about n × r × RTF × b × k, where:
  - RTF is the real-time factor;
  - b is about 4-6 bytes per spike in batched AER, with headers amortised;
  - k is the number of distinct destination nodes per spike.
- Today k is every hosting node. At several hundred nodes, broadcast would exceed 1 GbE at any useful n. Routed delivery, with k set by the shards that own targets and kept small by locality-aware partitioning, is therefore mandatory (M5).
- Graded-cell boundaries must send voltages only for graded cells, not whole layers.
- Latency: a per-step barrier over 1 GbE costs about 0.1-0.3 ms. That only matters near RTF 1, where phase 4 watermarks and the minimum axonal delay provide lookahead.

### Safety

- **Representation changes must be bit-identical.** Hashes of spikes, membrane state, weights and topology must match after N steps that include growth and pruning events.
- **Snapshot compatibility.** Snapshot formats stay readable both ways while the production orchestrator runs an older release.
- **Test isolation.** Emulation runs use an isolated orchestrator with `NM_DISCOVERY_DISABLE_DEFAULTS=1`, never the production orchestrator.
- **Load on the cpu-x hosts.** Keep emulation load small: cpu-b (2 Dec) and cpu-a (10 Dec) hard-locked under heavy build and network load. No builds on cpu-x hosts; copy binaries in.
- **Budgets.** Respect the host resource budget and Gail priority (`docs/runbooks/host-resource-budget.md` in swarmhpc).

## Milestones

**M0 — Instrument and measure the baseline.**
- Commit `examples/mem_audit.rs` (per-field bytes, import and export peaks, allocator state).
- Fix `estimate_runner_bytes` to within ±15 %.
- Report each node's measured bytes per network in heartbeats (`NetworkResources`).
- Measure the idle worker overhead O.
- Acceptance: on the shared brain, estimate within ±15 % of measured; heartbeat bytes within ±10 % of cgroup anonymous memory.

**M1 — Copy discipline.**
- `desired_shards` and the replica count take effect at runtime without an orchestrator restart.
- At most one warm replica per shard, on an anti-affine node.
- Warm replicas are not stepped; they are refreshed from checkpoints or the WAL (phase 6.3).
- Acceptance: three networks on seven nodes use at most 2× the per-network state cluster-wide, and a node with no active layers shows no `Runner::step` time.

**M2 — Compact state (bit-identical).**
- Sparse route maps and sparse connection presence (birth step per existing connection).
- Sparse storage for low-density blocks; dense f64 where density makes it cheaper.
- Rate-limited `malloc_trim` after imports, exports and structural rebuilds (glibc only).
- Acceptance: identical hashes against the previous release on the shared brain (≥200 steps) and on a small growth-plus-pruning network; shared-brain live bytes at or below 0.5 GiB; no step-time regression.

**M3 — Streaming state.**
- Chunked binary shard checkpoints with a manifest, replacing whole-network pretty JSON.
- Streaming import and export with a transient of at most +10 % of the shard.
- Periodic central backup of every running network from its owners (D7), with a bounded worst-case age reported in heartbeats.
- The orchestrator stores and forwards manifests and chunks and never decodes a whole network.
- **Streaming shard load (owner directive, 11 Dec 2026).** The node that loads a network reads the file incrementally and streams each shard's data directly to the node that will own it (and to that shard's one warm replica), with back-pressure. No process ever holds the whole network, and only the loading node needs the shared file store, so fully remote nodes need no access to it. Existing JSON snapshots load through the same path with an incremental parser. Design: `docs/design/streaming-shard-load.md`.
- Acceptance: the shared brain exports and imports on a 12 GB-capped worker with peak at most 1.1× live; orchestrator memory independent of network size.

**M4 — Full-biology sub-layer shards.**
- Lift `partition_storage_blocker` for growth, morphology and plasticity through phase 3.5 topology transactions.
- Connectivity-aware partitioning (phase 3.3/3.4).
- Acceptance:
  - a network with growth, morphology, plasticity and neuromodulation on, split into ≥16 shards, matches the single-node reference bit for bit where deterministic, or within the phase 2 tolerance where it is not;
  - the cut-edge fraction is reported.

**M5 — Routed spike delivery.**
- Owners send only to shards that own targets, one batch per destination per step.
- Graded voltages only for graded cells.
- Per-node bytes per second exported.
- Acceptance: on 16 nodes, bytes per node fall by ≥5× against broadcast, with no change to results.

**M6 — Emulation harness and proof runs.**
- **Full-size emulated nodes**: containers or cgroups with `MemoryHigh` 12G, a 4-CPU quota and a tc-shaped 1 Gbit link. 8-16 of them, placed within each host's budget.
- **Ratio-scaled emulated nodes** for 128-256 nodes:
  - memory, CPU and bandwidth all scaled by the same factor (for example 1/8: 1.5 GB, 0.5 CPU, 125 Mbit/s) with proportionally smaller shards;
  - the fixed overhead O and the link latency measured separately and added back analytically, because they do not scale.
- **Real A76 boards**: the CM5 nodes pi-1 to pi-5 (see Risks) calibrate E and the per-neuron step cost, run a full-size slice of V1-V7, and are the fully remote nodes for the streaming load (they do not mount the shared store). Binaries are copied in; nothing is built there.
- Acceptance: the V1-V7 report.

## Progress

- [x] `2026-12-10 ~19:40Z` Memory audit of the production shared brain completed (findings 1-6 and 8 above); harness kept locally, to be committed in M0.
- [x] `2026-12-10 23:49Z` Rolling restart of all six native workers on release 388aa55 with `MALLOC_ARENA_MAX=2` (swarmhpc #381). Anonymous memory per worker was 1.75-2.10 GiB right after the restarts; the settled value is pending, so do not attribute the drop yet.
- [x] `2026-12-11 ~02:40Z` 30 minutes after the rolling restart, the median `Runner::step` per node had fallen 5-40x (for example cpu-c 123 → 7.8 ms, gpu-b 306 → 7.2 ms). Before the restart every node but cpu-e was in swap at its cgroup `MemoryHigh` (1-4.5 GiB each), mostly from glibc arena retention. The shared brain was restored from its persisted state. Anonymous memory per worker was 1.96-2.42 GiB at +2 h.
- [x] `2026-12-11 05:54Z` At +6 h: anonymous memory 2.23-3.03 GiB per worker, swap 0-0.30 GiB, but median step time back up to 27-42 ms on the cpu-x workers and 88-95 ms on gpu-a/gpu-b, rising linearly since the restart. Cause: each worker's local copy grows independently (see Surprises, 11 Dec, corrected).
- [ ] M0 and M2 (with part of M3's import transient) are in review as aarnn_rust #124. Not merged. Measured on the shared snapshot with a counting allocator:
  - live after import 2423 → 814 MiB;
  - import peak 4787 → 2025 MiB, import time 67.7 → 1.4 s;
  - export peak 7528 → 5918 MiB;
  - estimate within +11 % (steady), +11 % (import) and +1 % (export) of measured.
  - Bit-identical against main on four runs, including the shared brain for 200 steps with a birth and morphology events.
  - Dense weights (667 of 814 MiB) remain for the rest of M2; the pretty-JSON export string remains for M3.
- [ ] M5 is in review as aarnn_rust #127 (draft). Not merged.
  - `NM_SPIKE_ROUTING=consumers` sends a layer's batch only to the hosts that read it; the default stays `broadcast`.
  - Bit-identical to broadcast in every test, including warm replicas and the displayed activity.
  - Mean bytes per host per step fall 5.5x on 16 in-process hosts (4.2x with the display feed on), 2.9x on 8.
  - **Production saves nothing yet.** Routing falls back to broadcast for networks with growth or morphology growth on, which is every deployed network, because growth is not shard-local. M4 is therefore the precondition for M5's savings in production.
  - Triplet plasticity (on in every biomimicry profile) makes every host read every layer's spikes, so plastic networks save only membrane voltages until the triplet means are reduced to one value per layer.
- [ ] M1 with owner-authoritative growth: started 11 Dec 2026 (branch fix/copy-discipline-growth-authority).
- [ ] M3: design started 11 Dec 2026 for the streaming shard load (D5).
- [ ] M4 and M6 not started.

## Validation and acceptance

The criteria are fixed before any data. Every run records the release SHA, flags, seeds and host placement.

- **V1 Memory.** No emulated Pi node exceeds 12 GB peak at any point (steady state, growth bursts, checkpoint, import, migration), and no node holds the whole network.
- **V2 Size.** The network's total state is ≥4× what one node can hold, and it runs on ≥128 nodes (ratio-scaled) and ≥8 nodes (full-size).
- **V3 Biology intact.** The same kernels and depth tier as production: growth, morphology, plasticity and neuromodulation on. Sharded results match the single-node reference bit for bit where deterministic, or within the phase 2 tolerance where not.
- **V4 Weak scaling.** With per-node load held constant, step time grows by ≤30 % from 8 to the largest node count (efficiency ≥70 %). The absolute real-time factor is reported, not gated.
- **V5 Bandwidth.** Steady-state per-node traffic stays below 50 % of the emulated link.
- **V6 Resilience.** Killing any one node loses no network. The replica or checkpoint restores it, and the memory budget already includes that replica.
- **V7 Function.** A closed-loop task still works when its network is sharded across ≥8 full-size emulated nodes. Use the shared brain's output and learning probes, or the fly or NAO closed loops, compared against the single-node run with the same seeds.

**Extrapolation to several hundred nodes** is reported only with a model validated against the measured runs: memory, traffic and step-time predictions must lie within ±20 % of measurement at every measured node count.

## Rollout, compatibility and rollback

- M0-M5 land behind flags, through the normal release path. Production keeps the layer path until the owner decides otherwise.
- Snapshot and wire formats stay readable both ways during mixed-version operation.
- Production rollouts use quiet restarts, one host at a time, with NAO and Gail links checked (`quiet-restart` policy).
- Rollback: disable the flags, or reinstall the previous package, which is cached on each node in `/var/cache/aarnn-rust`.

## Risks and mitigations

- **A76 speed is unknown.** Calibrate on real A76 hardware.
  - The estate already has Pi 5 class nodes: pi-1 to pi-5 are Raspberry Pi Compute Module 5 boards on a DeskPi Super6C cluster board (swarmhpc inventory group `deskpi_super6c`, 192.0.2.221-225). No boards need to be bought for calibration.
  - State on 11 Dec 2026: pi-3 is up (CM5 8 GB, Ubuntu 24.10, kernel 6.11 raspi, 4 KB pages, k3s agent). pi-1 (CM5 16 GB) answers but presents a changed ssh host key, which the owner must confirm before use. pi-2, pi-4 and pi-5 do not answer (2 and 5 have never booted an OS).
  - These nodes run 4 KB pages, not the 16 KB Pi OS default, so a 16 KB-page kernel needs one separate check.
  - One power control serves the whole Super6C board: power-cycling it reboots every slot.
  - ctl-host (RK3588) stays the Kubernetes control host and takes no compute load.
- **Emulating hundreds of full-size nodes needs more than 1.2 TB of RAM**, which the estate does not have. Use ratio-scaled nodes with fixed costs measured and added back (Decision D2), and state this limitation in the report.
- **Bit-identity slows representation work.** It stays mandatory: an unnoticed numeric change would invalidate every biological result.
- **cpu-x host hard locks under heavy load.** Cap emulation jobs, keep builds off the cpu-x hosts, and run one heavy job per host.
- **Ratio scaling hides latency effects.** Report the step-time share spent waiting on peers, and validate with real boards.

## Surprises & Discoveries

- 10 Dec: the largest memory consumer was allocator retention (about two thirds of gpu-b's worker), not the network.
- 10 Dec: warm copies are stepped, so a node with no active neurons burns CPU on every network it hosts.
- 10 Dec: the byte estimate used by the planner is wrong in both directions (−59 % and +336 % in two measurements).
- 11 Dec, corrected at +6 h: the 5-40x step-time drop after the restart had two causes, not one.
  - Swap: workers sat at `MemoryHigh` and in swap before the restart, and capped malloc arenas keep them out of it (anonymous memory 2.2-3.0 GiB per worker at +6 h, no meaningful swap).
  - **Independent growth on copies.** Before the restart each worker's local runner had grown to 7.7-9.7 thousand neurons, including workers that own almost no active shared-brain neurons (cpu-a 16, cpu-d/cpu-e/gpu-b 0). The restart dropped those local neurons. Since then they regrow, by about 400-600 neurons per hour on the cpu-x workers, while the orchestrator's network totals stay flat. Step time climbs with them: cpu-d 5.6 → 30.5 ms and gpu-b 8.3 → 83.8 ms median over 6 h. Gap junctions (25x), learning (21x), weight maintenance (10x) and connection presence (100x) grew most.
  - So growth on stepped copies, not swap alone, made the shared brain slow, and it will return to the pre-restart step times within about a day. M1 (warm copies are not stepped) and M4 (growth through topology transactions, shard-local) remove it.
- 11 Dec (#124): the point-only morphology reconstruction built a 2.4 GiB edge list over about 60 s, only to then reject it for exceeding its 50k-edge budget. That was most of the import peak.
- 11 Dec (#124): a network built without morphology draws its initial weights from an unseeded RNG, so two runs of the same config differ. The reproducibility tests work around it by exporting a start state.
- 10 Dec: spike batches go to every hosting node, not just consumers.
- 11 Dec (#127): many reads are brain-wide (neuromodulator signal, drive pools, superdense resonance, volume transmission, world model, plasticity gate, triplet trace means). Each shard derives them from its own copy of every layer, so routing cannot cut traffic to the synaptic boundary alone without changing results.
- 11 Dec: faster workers cost CI time. After the arena fix each worker uses 5-6 cores, and the X64 verify job on the same hosts went over its 90-minute limit twice (#126).

## Decision Log

- **D1 (10 Dec 2026, owner directive):** scale by distribution, never by simplifying neurons or kernels to fit small nodes.
- **D2 (10 Dec 2026):** hundreds of nodes are demonstrated with ratio-scaled emulation plus calibration on real A76 boards, because full-size emulation needs more than 1.2 TB of RAM.
- **D3 (10 Dec 2026):** warm redundancy is one anti-affine replica per shard (phase 6), replacing one copy per node.
- **D4 (11 Dec 2026, owner directive):** growth stays on for every AARNN network. C. elegans growth stays on too, capped at its 302-neuron connectome: a neuron that dies or is pruned is replaced up to 302. The copy-growth cost is therefore fixed by M1 (copies are not stepped) and owner-authoritative growth (M4 topology transactions), never by turning growth off, not even on copies.
- **D5 (11 Dec 2026, owner directive):** large networks load by streaming each shard from the loading node straight to its owner (M3). No whole-file load on any node, and no shared-store access needed on remote nodes.
- **D6 (11 Dec 2026):** A76 calibration and the real-hardware runs use the estate's CM5 nodes (pi-1 to pi-5) rather than new boards.
- **D7 (11 Dec 2026, owner directive):** every running network is backed up centrally and periodically, from the owners' live state, streamed from remote owner nodes to the loader/store node, so a network restart restores from a recent central copy. M1 must not leave any backup reading a copy that is no longer stepped. Design: `docs/design/streaming-shard-load.md` section 5.
- **D8 (11 Dec 2026, owner directive):** saving must scale to an 86-billion-neuron network spread across many nodes. No node (owner, store or orchestrator) ever holds the whole network to save or restore it. Owners stream blocks from live state without cloning. The central backup is one manifest per cut over blocks sharded across store nodes. Checkpoints are incremental, and restore is the streaming load in reverse.
- **D9 (11 Dec 2026, owner directive):** a network restores to the nodes available at that time, never to its original node set. Backups are node-independent (addressed by shard, row group and block, with stable neuron IDs). Restore re-plans and can re-partition onto more, fewer or different nodes with identical results. Store blocks are replicated across store nodes, so losing one loses no backup.

## Outcomes & Retrospective

Not started.
