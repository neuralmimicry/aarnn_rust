# Retiring a network

Retiring takes a network out of the cluster for good: the orchestrator
stops placing it, every node that holds it unloads it, and no restart or
worker report brings it back. Nothing is deleted. Its central owner backups
(D7, [central-backup.md](../design/central-backup.md)) stay where they are,
so a retired network can still be studied or restored by hand.

Retiring is not a pause. To pause a network, use
`--cluster-control-action stop`.

## Command

Run it from any host that can reach the orchestrator's gRPC port:

```bash
aarnn_rust \
  --orchestrator-addr http://<orchestrator>:50051 \
  --cluster-control-network <network_id> \
  --cluster-control-action retire \
  --cluster-control-reason "<why, kept in the tombstone>"
```

- `--cluster-control-network` is required. A retire never picks a network
  for you.
- `--orchestrator-bearer-token`, or `NM_ORCHESTRATOR_BEARER_TOKEN`, is sent
  as with the other control actions.
- The reason is optional. Without one, the tombstone says
  `retired by an operator`.

The orchestrator replies with which backup confirmed the network and where
the tombstone was written:

```text
Sent retire to network 'drosophila_banc_0' via http://...:50051
network drosophila_banc_0 retired: final owner backup 412 (SHA-256 ...) confirmed; UnloadNetwork sent to qc02, sm01; tombstone /.../owner-backups/drosophila_banc_0/retired.json
backup_used=final last_backup_seq=412 last_backup_sha256=... unloaded_nodes=qc02,sm01 tombstone=/.../owner-backups/drosophila_banc_0/retired.json already_retired=false
```

If you run the command again, the reply comes from the tombstone with
`already_retired=true`, and nothing changes.

A secured management API (`management_v1`) offers the same operation as
`OperationKind.RETIRE`. It needs the `Retire` capability, which is
control-level: holding `Operate` does not grant it. The web UI cannot
retire a network.

## What the orchestrator does, in order

1. **It refuses unless a backup is confirmed.** It first tries to take a
   final backup of every layer from that layer's owner. While it does, it
   holds the backup gate so that scheduled backups wait, and it takes no
   cluster lock. If an owner cannot be reached, it uses that layer's
   newest confirmed backup instead. Every backup file it names is checked
   against its catalog's size and SHA-256. If any layer has no confirmed
   backup, or a file fails the check, the retire is refused with
   `FAILED_PRECONDITION ... nothing changed`. `backup_used` is `final`
   when every layer's backup was taken or confirmed during this retire, and
   `latest` otherwise. Final backups taken by a retire are never pruned.
2. **It writes the tombstone** to `owner-backups/<network>/retired.json`.
   The tombstone records `retired_at_ms`, `reason`, `backup_used`,
   `last_backup_seq`, `last_backup_sha256`, every layer's restore point,
   the generation's `source_sha256` and `prepared_sha256` when its startup
   spec declared them, and the nodes it was unloaded from. The tombstone is
   written before anything is unloaded. If the orchestrator crashes after
   that, it restarts with the network retired, and every node still
   reporting the network is told to unload it.
3. **It sends `UnloadNetwork`** to every holder: owners, warm copies,
   replicas, and any node that reports the network or has commands queued
   for it.
4. **It forgets the network:** the registry, placement and capacity state,
   runtime metrics, held payloads, load records, pins, alerts, and queued
   commands are all cleared. The cluster lock is held only for this
   in-memory step. No I/O or network call is made while it is held.

Networks on the stable-worker profile are refused, because their workers
ignore a legacy unload. Retire them through a stable migration.

## While it is retired

- **Restarts.** At start, the orchestrator does not read the catalog of a
  directory that has a `retired.json`, and does not restore or build that
  network. The network is also not built from its configured file. A
  tombstone that cannot be read still retires its network, and the error is
  logged.
- **Worker reports.** A worker that joins or heartbeats while still
  reporting the network is not registered for it. Its metrics are ignored,
  one `UnloadNetwork` is queued for it, and an `[alert]` is logged.
- **Startup (fleet) specs** with the retired id are handled as described
  next.

## A new release under the same id

A startup spec (`NM_ORCHESTRATOR_NETWORK_SPECS`) may declare which source a
release was built from:

```json
{"network_id": "drosophila_banc_0", "network_path": "...",
 "source_sha256": "<64 hex>", "prepared_sha256": "<64 hex>"}
```

At start, before any startup network registers, the orchestrator decides
each retired id from what its spec declares:

- **A new release.** The spec declares a `source_sha256` or
  `prepared_sha256`, and none of its digests matches the retired
  generation's. The retired generation's digests are its declared source,
  its prepared copy, and its backups. The old directory is renamed to
  `owner-backups/_retired/<network>-<YYYYMMDDTHHMMSSZ>/`, and nothing is
  deleted. An archive with the same name is never replaced. The new
  release then starts fresh, with no restore point.
- **Stays retired.** The spec declares the same digest, or declares no
  digest at all, or the tombstone cannot be read. The orchestrator logs an
  `[alert]`, and the spec is not built or registered.

A malformed digest in a spec stops the orchestrator at start.

## Retiring `drosophila_banc_0` (the placeholder)

```bash
aarnn_rust \
  --orchestrator-addr http://<orchestrator>:50051 \
  --cluster-control-network drosophila_banc_0 \
  --cluster-control-action retire \
  --cluster-control-reason "placeholder, not the BANC connectome (18,189 neurons, zero recurrent weights); backups archived on qc01"
```

The placeholder's spec does not declare the BANC source hashes. When the
real connectome ships under the same id, its fleet spec must carry
`source_sha256` and `prepared_sha256`. Without them it stays retired.

## Limits

- Only a registered network can be retired. A startup network still being
  prepared must register first.
- A node keeps reporting the network until it applies its unload. Those
  reports are refused, as described above.
- `_retired` is reserved as a directory name under the backup root, so no
  network can use it as an id.
- To undo a retire, do it by hand: stop the orchestrator, then move
  `retired.json` out of the network's directory. The catalog and backups
  next to it are intact.
