# Incremental owner backups, and one restore round per network

This ExecPlan is a living document maintained under `.agent/PLANS.md`.

## Purpose and observable outcome

The orchestrator backs up every owner of every network (D7,
`docs/design/central-backup.md` section 8) about every 18 minutes. Each
backup is a whole compact JSON snapshot of the owner's runner: about
10.7 GB a cycle in production, close to 800 GB written to the store each
day, almost all of it unchanged or nearly unchanged since the last cycle.

The owner decided on 29 Dec 2026 (items 12 and 13 of that day's list):

- back up incrementally, at the same cadence, writing only what changed,
  while a complete backup (the composition of the smaller ones) is always
  available as a full restore;
- fix the `layers [...] have different restore points` warning that the
  warm-copy nodes of the shared network logged about twice an hour each.

Observable outcome:

1. After the first full backup of an owner's line, later backups of it are
   written as deltas (`b<seq>-l<layers>.snapshot.delta`) against that full
   backup, the line's base. Every reader of a backup (restore loads,
   payload streaming, metadata, digest checks, the startup restore copy)
   sees the delta as the full snapshot it composes, byte for byte, checked
   against the SHA-256 the owner streamed.
2. A base is never pruned while a delta of it is kept, and a delta whose
   base is missing, damaged or replaced is no restore point. A new base is
   written every 6 hours, when the newest delta is larger than half the
   snapshot, or when the base is unusable.
3. A node that refused a warm copy of a network for lack of memory is not
   sent each newer backup of it (a new fingerprint each time) while it still
   lacks the room.
4. The owners of a network with several are backed up back to back in one
   round whose id their catalog entries record. A warm copy that spans
   several owners' lines is logged as information naming each layer's
   restore point and round; an owner's active layers from replicas stay a
   warning.

## Specification authority and traceability

`docs/specifications/distributed-whole-brain-emulator-v1.1.md`:

- Section 14.4: "Incremental/delta checkpoints may be used, but restoration
  depth shall be bounded by periodic full checkpoints or compaction." The
  depth here is always one: a delta is of a full backup, never of a delta.
- INV-012 (a checkpoint is immutable after publication). A delta and its
  base are written once under new names (temporary file, verified, renamed
  without replacing); nothing rewrites either. The catalog is the manifest.
- Section 14.5 (a consistent brain-level export needs a consistent cut;
  independently latest shard checkpoints are insufficient). Rounds shorten
  the gap between a network's owners' restore points from up to an
  interval to about one export; they are not a consistent cut. Assembling
  one runner from several owners' layers remains phase 5 of the central
  backup design (M4).

Owner directives: growth stays on for every network
(`growth-on-by-default`); backups never block running networks; streaming
per-shard loads stay as they are; existing backups and seed archives are
never deleted.

## Prerequisites and phase boundary

- D7 owner backups (central backup design section 8), with the per-network
  backup gate that serialises a network's backups, and the store's
  generations-based pruning.
- #197 (a migration handoff lands its final state when owner backups
  restore) merged first: this branch was cut from it.

The phase ends with code and tests merged and the rollout described below.
Production rollout is a separate, owner-sequenced step.

## Scope and explicit non-goals

In scope: the delta format and its encoder and composer
(`src/backup_delta.rs`); catalog support for deltas, retention and the
delta policy (`src/central_backup.rs`); writing a backup as a delta while it
streams (`src/snapshot_transfer.rs`, `src/distributed.rs`); readers seeing
composed snapshots (`src/runner.rs`, `src/load_payload.rs`); the refusal
hold for warm loads and backup rounds (`src/distributed.rs`); the warm-copy
note (`src/central_backup.rs`).

Non-goals:

- Per-layer assembly of one runner from several owners' files (M4).
- A binary or block checkpoint format (central backup design phase 2), and
  dirty tracking inside the runner (phase 3). The delta is computed from the
  serialised JSON, so the runner and the owners change nothing.
- Compressing full backups. A full backup stays plain JSON so every release
  can read it.
- Shipping deltas to workers. A worker is still sent the composed snapshot.

## Repository orientation

- `src/backup_delta.rs`: format, `encode`, `encode_file`,
  `encode_open_file`, `Composed`, `open_snapshot`, `ChannelReader`.
- `src/central_backup.rs`: `BackupEntry::delta` and `DeltaOf`,
  `BackupEntry::round`, `BackupCatalogRepr` (serialised catalog with
  `delta_entries`), `BackupCatalog::{composes, delta_base_for, prune,
  describe_restore_points}`, `DeltaPolicy`, `held_snapshot_path`,
  `NOTE_PREFIX`.
- `src/snapshot_transfer.rs`: `DeltaTarget`,
  `write_snapshot_stream_to_new_file_or_delta`, `FrameSink`.
- `src/distributed.rs`: `OwnerBackupReservation::{delta_base,
  written_delta}`, `start_owner_backup`, `write_owner_backup`,
  `finish_owner_backup`, `next_owner_backup` with `OwnerBackupRound`,
  `refusal_covers_warm_load`, `PlannedBackedLoad::send`.
- Tests: `src/backup_delta.rs` (unit, randomised and a grown, learned
  network), `src/central_backup.rs` (catalog, policy, readers, warm-copy
  note), `src/distributed_delta_tests.rs` (orchestrator end to end),
  `src/distributed.rs` (refusal hold, rounds).
- Commands: `cargo test --locked --all-features --lib -- backup_delta
  central_backup delta_tests snapshot_transfer load_payload warm_refusal
  one_round`; CI (`Verify (X64)`, `Verify (ARM64)`) is the gate.

## Architecture and safety constraints

### Delta format

`AARNNDL1`, a little-endian `u32` header length, a JSON header (version,
base file name, base bytes and SHA-256, the composed snapshot's bytes and
SHA-256), then a zstd stream of operations: `COPY n` (the next `n` bytes of
the base), `SKIP n` (skip `n` base bytes), `LIT n` and `n` bytes, `END`.
Lengths are LEB128. The base cursor never moves backwards, so composing
reads the base once, front to back, and a restore streams: memory is one
window, never a whole snapshot.

The encoder walks the base and the new snapshot as JSON token streams in
lockstep, copying byte-equal tokens and runs, matching object members by
key (bounded look-ahead), and falls back to literals for anything else. It
never fails on content: a base that is not JSON, or a structure that
changed, costs literal bytes only. The composed length and SHA-256 are
checked against the owner's metadata before the file is placed; composing
checks them again.

### Writing a backup

`start_owner_backup` picks the line's base (`delta_base_for`: the newest
valid full entry with the same sorted layers and source node, not an
import, younger than `rebase_after`, whose newest delta is at most
`max_ratio` of the snapshot). The stream is then written through an encoder
on a blocking thread, fed by a bounded queue of frames (16): the owner's
export is never buffered whole, and a slow encoder slows the stream (the
owner's export thread holds its captured copy for longer; stepping is not
affected). A base that is missing or of the wrong size makes the backup
full, logged.

### Catalog and retention

Deltas are serialised in the catalog's own `delta_entries` list. A release
that predates deltas keeps that list as an unknown field and sees only full
entries, so it restores from the newest base. `valid()` counts a delta only
while its base is listed, full and valid (`composes`). `prune` keeps every
base of a kept delta (`keep_delta_bases`). The per-network gate already
serialises a network's backups, so a base cannot be pruned while a delta of
it is being written.

### Restores

Every reader opens backups with `open_snapshot`, which composes a delta on
the fly. A restarted orchestrator holds a composed copy
(`.restore-<file>.snapshot.json`, SHA-256 checked) of a delta primary for
its startup restore, and removes other such copies.

### Warm refusals and rounds

A refusal of a warm load holds any warm load of the network that needs at
least the refused peak, or more than the node can take now
(`refusal_covers_warm_load`); owner loads keep the fingerprint rule. In
`next_owner_backup`, a due owner of a network with other live owners starts
a round; the others are chosen next, due or not, with the same round id.

## Milestones

1. Delta format, encoder and composer with exactness tests (done).
2. Catalog, retention, policy and readers (done).
3. Orchestrator writes deltas, end-to-end tests (done).
4. Warm refusal hold, rounds and the warm-copy note (done).
5. Production measurement of delta sizes against real backups (done, below).
6. Rollout (owner-sequenced; not part of this branch).

## Progress

- 2026-12-29 09:40Z: format, encoder, composer and unit tests.
- 2026-12-29 10:17Z-10:34Z: measured on production backups with a
  standalone build of the encoder (read-only on the store, low CPU and I/O
  priority; outputs removed). Results under Validation.
- 2026-12-29 10:30Z: orchestrator integration; 174 targeted tests pass.
- 2026-12-29 10:40Z: warm refusal hold, rounds, warm-copy note and tests
  (285 targeted tests pass).
- 2026-12-29 10:43Z-10:48Z: short shared tokens inside literal runs
  written as literals (`OpWriter::copy_short`): 8x fewer operations on the
  shared network, its encode 44 % faster and its delta 9 % smaller;
  measured again on production backups.

## Validation and acceptance

Exactness (all composing to the same SHA-256 and bytes):

- `backup_delta::tests::random_mutations_always_compose_exactly` (2000
  random edits of JSON documents, including structure changes),
  `composing_reproduces_every_kind_of_change_exactly`,
  `a_base_that_is_not_json_still_composes_exactly`,
  `a_tampered_delta_never_composes_quietly`.
- `backup_delta::tests::a_grown_and_learned_network_restores_exactly_from_base_and_delta`:
  a network with growth and plasticity on, a base after 40 steps and deltas
  after 20, 60 and 120 more steps. Each composed restore has the live
  snapshot's SHA-256, its weights changed, its cell counts changed (growth),
  it loads into a runner whose simulation compares equal to the live one,
  and the restored runner and the live twin step identically for 15 more
  steps.
- `distributed::delta_tests::later_backups_are_deltas_that_restore_the_owners_exact_state`:
  orchestrator and owner end to end; the restore point is a delta, its
  composed restore equals the owner's runner (time, weights, runtime state).
- `central_backup::tests::readers_see_an_incremental_backup_as_its_composed_snapshot`,
  `a_delta_needs_its_base_and_retention_always_keeps_it`,
  `the_delta_policy_rebases_by_age_size_line_and_replacement`,
  `deltas_are_listed_apart_so_older_releases_see_only_full_backups`.
- `distributed::tests::a_warm_refusal_holds_newer_warm_loads_of_the_network`,
  `the_owners_of_a_network_are_backed_up_in_one_round`,
  `central_backup::tests::a_warm_copy_spanning_owner_lines_is_noted_with_its_restore_points`.

Production measurement (29 Dec 2026, real backup files, final encoder;
every composed result byte-identical to the new snapshot):

| Line | Base | Snapshot | Delta | Encode | Compose and compare |
|---|---|---|---|---|---|
| shared network, layer 0 | previous cycle | 4.66 GB | 1.25 GB (26.9 %) | 152 s | 25 s |
| shared network, layers 1-2 | previous cycle | 1.90 GB | 0.67 GB (35.1 %) | 70 s | 8 s |
| tenant network | previous cycle | 4.16 GB | 6.5 MB (0.16 %) | 42 s | 2 s |
| NAO body network (laptop) | previous cycle | 19 MB | 0.61 MB (3.2 %) | 0.2 s | - |

With the first encoder (one operation per changed value and separator) the
layer-0 delta was 1.37 GB (29.5 %) in 269 s, and 1.32 GB (28.5 %) against a
base 4 days old; layers 1-2 against a base 5 days old 0.75 GB (39.2 %); the
tenant network against a base 4 days old 7.1 MB (0.17 %). The shared
network learns continuously, so most of its weights change every cycle:
its deltas are near the size of compressed text, and barely grow with the
base's age. Timings are on the store host at low CPU and I/O priority.

Expected bytes written a day, at the measured cadence (about 73 cycles a
day, 10.7 GB a cycle, about 780 GB a day) and a base every 6 hours:

| Line | Full today | With deltas |
|---|---|---|
| shared, layer 0 | 340 GB | 4 x 4.66 + 69 x 1.25 = 105 GB |
| shared, layers 1-2 | 139 GB | 4 x 1.90 + 69 x 0.67 = 54 GB |
| tenant | 304 GB | 4 x 4.16 + 69 x 0.0065 = 17 GB |
| total | about 780 GB | about 175 GB (-77 %) |

## Rollout, compatibility and rollback

- Orchestrator-only change: workers are sent composed snapshots as before,
  and nothing changes in the worker protocol. Deltas are on by default;
  `NM_OWNER_BACKUP_DELTA=0` turns them off (every backup full again).
  `NM_OWNER_BACKUP_DELTA_REBASE_SECS` (default 21600) and
  `NM_OWNER_BACKUP_DELTA_MAX_RATIO` (default 0.5) tune the policy.
- Existing full backups restore unchanged and are the first bases.
- Rollback to an older release: it reads the catalog, keeps the delta list
  untouched, and restores from the newest base (at most 6 hours old) or
  from a newer full backup it writes itself. A rolled-back release that
  prunes may remove a base whose deltas it does not know, which leaves
  those deltas no restore point when the new release returns (they are
  then skipped; the next backup is full). Turn deltas off before a
  rollback that must keep the newest point.
- Costs to watch after rollout: orchestrator CPU (one core for about 4.5
  minutes in each 18-minute cycle at the measured encode rates), the store
  reads of each base (a base is read once per delta; it is usually in the
  store host's page cache), and the owner export held for the encode
  (about 2.5 minutes for the 4.66 GB line, within the 30-minute backup
  timeout and the 120-second frame stall).

## Risks and mitigations

- A bug in the encoder could store a delta that composes wrongly. The
  composed length and SHA-256 are checked before the file is placed and on
  every read; a mismatch fails the backup or the read, never restores
  silently. Randomised and real-network tests cover exactness.
- A missing base: the delta is no restore point, the next backup is full,
  and the restore falls back to the newest valid entry.
- Encoder speed on slow cores: deltas off by switch; follow-up below.

## Surprises & Discoveries

- The shared network's deltas are about 27-35 %, not the 3 % of the NAO
  body network: nearly every weight changes in 18 minutes. Most of the gain
  there comes from compression of the changed numbers.
- The restore-point warning was not the backups' doing alone. Every new
  backup of either owner gave the warm-copy loads a new fingerprint, and a
  refusal held only for the fingerprint it refused, so each warm node was
  sent, and refused for memory, every newer backup (about 38 warnings in 3
  hours on two nodes).

## Decision Log

- 2026-12-29: deltas against full backups only (depth one), not chains:
  bounded restore cost, simple retention, no compaction step.
- 2026-12-29: the delta is computed from the serialised JSON rather than
  from dirty tracking in the runner: no change on the owners, no pause, and
  exactness is checkable against the owner's own digest.
- 2026-12-29: full backups stay uncompressed JSON for every release's
  restores and rollback.
- 2026-12-29: rounds, not round-consistent restore selection: choosing an
  older complete round for a single restarted owner would lose up to one
  cycle of its learning. A consistent cut needs M4.

## Outcomes & Retrospective

To be completed after rollout: measured bytes a day on the store, backup
durations, and whether the warm-copy refusals stopped. Follow-ups: a faster
encoder for arrays of changed numbers (the shared network's tokenizer cost),
and M4 for consistent multi-owner restores.
