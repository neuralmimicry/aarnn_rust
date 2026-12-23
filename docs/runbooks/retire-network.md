# Retiring a network

Retiring takes a network out of the cluster for good: the orchestrator
stops placing it, every node that holds it unloads it, and no restart or
worker report brings it back. Nothing is deleted. Its central owner backups
(D7, [central-backup.md](../design/central-backup.md)) stay where they are,
so a retired network can still be studied or restored by hand.

Retiring is not a pause. To pause a network, use
`--cluster-control-action stop`.

## Command

Run it from any host that can reach the orchestrator's gRPC port. The
control bearer must be in `NM_ORCHESTRATOR_BEARER_TOKEN` in your
environment:

- In an AARNN pod, it is already set from the cluster bearer Secret.
- Anywhere else, read it into the environment without echoing it, for
  example with `read -rs NM_ORCHESTRATOR_BEARER_TOKEN && export
  NM_ORCHESTRATOR_BEARER_TOKEN`.

Never pass it with `--orchestrator-bearer-token`. Arguments are visible in
the process list and in shell history.

```bash
aarnn_rust \
  --orchestrator-addr http://<orchestrator>:50051 \
  --cluster-control-network <network_id> \
  --cluster-control-action retire \
  --cluster-control-reason "<why, kept in the tombstone>"
```

- `--cluster-control-network` is required. A retire never picks a network
  for you.
- The reason is optional. Without one, the tombstone says
  `retired by an operator`.

The orchestrator accepts the retire only when the request carries
`authorization: Bearer <token>` matching its own
`NM_ORCHESTRATOR_BEARER_TOKEN` or `NM_MANAGEMENT_BEARER_TOKEN`. The
comparison is constant-time. Otherwise it answers `UNAUTHENTICATED`, and
nothing changes:

- **No bearer sent.** The CLI checks first and stops before sending.
- **Wrong bearer.** The retire is refused.
- **Orchestrator has no bearer configured.** It fails closed, and
  trusted-network mode (`NM_INSECURE_TRUSTED_NETWORK=1`) does not bypass
  this.

With live mTLS on (`NM_CAUSAL_TRANSPORT_LIVE`), the retire must also carry
this node's session identity. The CLI attaches it from `NM_NODE_ID` and
`NM_CAUSAL_NODE_TOKEN`.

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

With `NM_ORCHESTRATOR_BEARER_TOKEN` in the environment, as above:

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

## Other control actions: audit now, enforcement next

The orchestrator's gRPC port is plain HTTP on the cluster network. Today
any host that reaches it can send START, STOP, REPEAT, RESET or NEW to any
network, as well as growth, weight and config updates. Only RETIRE is
refused without a valid bearer.

The other updates run in audit mode. They are still applied. Each one
without a valid bearer is counted by action and verdict:

- `missing`: no bearer sent.
- `invalid`: not a configured bearer.
- `unconfigured`: the orchestrator has none configured.

The orchestrator logs one line per peer and action every 10 minutes:

```text
[security] UpdateNetwork stop of network "net" from 192.168.1.30:40000 (node id header "qc02") without a valid control bearer (missing): accepted (audit only, not enforced yet); ...
```

The counts appear in two places:

- In `GetSystemStatus`: `control_auth_audit`, with the last peer and node
  id header of each action and verdict, and `control_bearer_configured`.
- On the Prometheus endpoint, when it is served
  (`NM_AUTOSCALE_METRICS_ADDR`): `aarnn_control_unauthenticated_total{action,verdict}`
  and `aarnn_control_bearer_configured`.

Management API calls are authorised by the management credentials, so they
are not counted.

**Planned enforcement** (a later release):

1. Run with the audit for at least a week. Give every caller in the
   counts the cluster bearer, using the `[security]` lines to find them.
   Expected callers are the native workers, the web UI, the control API,
   and Gail's mirror path.
2. Once the counts stay at zero, a release refuses every mutating update
   without a valid bearer, as RETIRE already is. It ships behind a switch,
   so it can be turned on first and turned off if a missed caller
   appears.
3. Remove trusted-network mode for control updates (swarmhpc phase 2,
   `continuum_tenant_aarnn_cluster_auth_enforce`).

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
