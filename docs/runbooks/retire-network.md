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
network drosophila_banc_0 retired: final owner backup 412 (SHA-256 ...) confirmed; UnloadNetwork sent to cpu-c, gpu-b; tombstone /.../owner-backups/drosophila_banc_0/retired.json
backup_used=final last_backup_seq=412 last_backup_sha256=... unloaded_nodes=cpu-c,gpu-b tombstone=/.../owner-backups/drosophila_banc_0/retired.json already_retired=false
```

If you run the command again, the reply comes from the tombstone with
`already_retired=true`. No backup is taken and the tombstone does not
change. If the network was registered again in the meantime (for example
under a release that predates tombstones), it is unloaded and forgotten
again.

A secured management API (`management_v1`) offers the same operation as
`OperationKind.RETIRE`. It needs the `Retire` capability, which is
control-level. Holding `Operate` does not grant it, and neither does
`NM_MANAGEMENT_PRINCIPALS`. Only the principals named in
`NM_MANAGEMENT_RETIRE_PRINCIPALS` (comma-separated, empty by default) have
it, and that list grants nothing else. The web UI cannot retire a network.

The retire runs on the orchestrator as its own task. If the client gives
up or its connection drops, the retire still runs to the end. Run the
command again to see the result. The reply then comes from the tombstone.

## What the orchestrator does, in order

1. **It refuses unless a backup is confirmed.** It first tries to take a
   final backup of every layer from that layer's owner:
   - Before anything else it marks the network as being retired, then it
     holds this network's backup gate. The backup scheduler passes the
     network by without waiting and goes on with other networks' backups.
     No cluster lock is held.
   - A node streams one backup at a time. An owner that is already
     exporting a backup of another network finishes that first, and the
     wait counts against the bound below. Two export memory peaks never
     meet on one worker. Owners on different nodes export side by side.
   - Each owner gets `NM_RETIRE_BACKUP_TIMEOUT_SECS` (default 120 s), from
     connecting to the end of the export, not the scheduled backups' 30
     minutes. A scheduled backup of this network that is already running
     is waited for within the same bound. Its file is kept, but it is not
     recorded, since the retire takes its own. If it takes longer, the
     retire is refused with `UNAVAILABLE`, nothing changes, and the
     network's scheduled backups go on as before.
   - A paused owner that is still at the step of its last confirmed
     backup is not exported again. That backup is confirmed instead, so
     the owner has no export memory peak. Any other owner is exported,
     paused or not.
   - If an owner cannot be reached or runs out of time, that layer's
     newest confirmed backup is used instead.

   Every backup file it names is checked against its catalog's size and
   SHA-256. If any layer has no confirmed backup, or a file fails the
   check, the retire is refused with `FAILED_PRECONDITION ... nothing
   changed`. `backup_used` is `final` when every layer's backup was taken
   or confirmed during this retire, and `latest` otherwise. From the moment the
   retire picks its restore points, the files it names are never pruned.

   Backup files are always written as new files and never replace one
   already there:
   - Each is written to a temporary `.<name>.partial-*` file and then
     hard-linked to its name, and a link never replaces a file. A transfer
     that fails, times out or is cancelled removes its temporary file.
   - On a filesystem that refuses hard links (`EPERM`, `EXDEV`,
     `EOPNOTSUPP`), the file is renamed with `RENAME_NOREPLACE`, which
     also never replaces one.
   - Where that flag is not supported either (`EINVAL`, as NFS answers,
     `ENOSYS` or `EOPNOTSUPP`), the name is checked and then renamed to. A
     file created between the check and the rename would be replaced, so
     the orchestrator logs an `[alert]` once per filesystem, with both
     errnos. Only a name that does not exist counts as free. A check that
     fails any other way (`EIO`, `ESTALE`, `EACCES`) fails the backup. The production
     store on NFS supports hard links, so it does not get this far.
   - A reserved name that is already on disk, for example a file left by
     an undo, is kept, and the backup takes the next free name.
2. **It writes the tombstone** to `owner-backups/<network>/retired.json`.
   From then on the network counts as retired, even if the retire stops
   before its end: the tombstone's backups are never pruned, and the
   network is never backed up again.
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
5. **It renames the catalog** from `catalog.json` to
   `catalog.retired.json` in the same directory. Nothing is deleted. A
   release that predates tombstones then finds no catalog to restore from.
   The catalog is never written again while the network is retired.

A scheduled backup never waits behind a retire, because the scheduler
passes the network by. A scheduled backup that was already running when the
retire started, or an export that finishes after it, finds the network
being retired or retired. It records nothing, writes no catalog, and
removes no file. A file it wrote is kept, and nothing records it. The
orchestrator logs a `[warn]` with the file's path, so you can find it. The
same is logged for a backup file placed after its transfer was abandoned (a
timeout or a cancel). Such files are never removed automatically.

Networks on the stable-worker profile are refused, because their workers
ignore a legacy unload. Retire them through a stable migration.

## While it is retired

- **Restarts.** At start, the orchestrator does not read the catalog of a
  directory that has a `retired.json`, and does not restore or build that
  network. The network is also not built from its configured file. A
  tombstone that cannot be read still retires its network, and the error is
  logged.
  - The tombstones are read before the status is first served. From the
    first `GetSystemStatus` on, the network is listed in
    `retired_networks` and worker reports of it are refused, even while
    the owner backups are still opening.
  - A retired network's directory that still has `catalog.json` (the
    orchestrator stopped between the tombstone and the rename) has it
    renamed at start. If `catalog.retired.json` is already there too, both
    are kept and the error is logged.
- **Worker reports.** A worker that joins or heartbeats while still
  reporting the network is not registered for it. Its metrics are ignored,
  one `UnloadNetwork` is queued for it, and an `[alert]` is logged.
- **The web UI's workspace copy.** `GetSystemStatus` lists the network
  in `retired_networks`. A web UI that reads it leaves its local copy of
  the network alone, as it does for a network the cluster runs. It does
  not step it, and it does not save it over
  `runtime/users/system/workspaces/<network>/latest.snapshot.json`.
  - The web UI remembers the networks the cluster runs, is building or
    retired in `runtime/_coordination/cluster-networks.json`. Ids only
    join that set. An orchestrator that restarts (an empty or partial
    registry) or cannot be reached never turns a cluster network, the
    shared brain's included, into a local one.
  - A web UI with nothing remembered that cannot reach the orchestrator
    steps and writes no workspace until the orchestrator answers. Until
    then it refuses every step, save, reset, new, repeat and import, and
    every workspace creation and deletion. A `cluster-networks.json`
    written by an older release (one without a `format`) only adds its
    ids: the older release replaced the ids on every answer, so its file
    may be empty or partial.
  - The orchestrator's status says when its startup networks are known
    (`startup_networks_known`). An answer from an orchestrator that is
    still starting decides nothing, however long its start takes. An
    older orchestrator does not say so; an answer from one that runs no
    network is believed only once it has held for two minutes.
  - The status also names every network the orchestrator holds owner
    backups of (`backed_up_networks`), registered yet or not, since one
    that is not yet registers when a worker reports it. The web UI leaves
    those to the cluster too. One case is left open: a network that only
    ever registers from a worker's report and has no owner backup yet is
    unknown until it registers. A web UI with nothing remembered may step
    its own copy of such a network until then.
  - A workspace whose network the cluster runs is known as such from the
    first request after a restart, not from the web UI's next scheduler
    tick. Its workspace cannot be deleted from the web UI.
  - Only the operator turns a cluster network back into a local one:
    `NM_RUNTIME_LOCAL_NETWORKS=<id>,<id>` for those ids, or
    `NM_RUNTIME_STEP_CLUSTER_NETWORKS=1` for every copy (the rollback to
    before D7).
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
each retired id from what its spec declares. One digest decides: the
`prepared_sha256` when the spec declares one, since the prepared copy is
what is loaded, and otherwise the `source_sha256`. The same source
prepared anew is therefore a new release. If preparation is not
deterministic, every preparation has a new `prepared_sha256`, so each one
counts as a new release, even from the same source. When a release must
stay retired, keep its prepared copy and digest rather than preparing it
again.

- **A new release.** The deciding digest is none of the retired
  generation's. The retired generation's digests are its declared source,
  its prepared copy, and its backups. The old directory is renamed to
  `owner-backups/_retired/<network>-<YYYYMMDDTHHMMSSZ>/`, and nothing is
  deleted. An archive with the same name is never replaced. The new
  release then starts fresh, with no restore point.
- **Stays retired.** The deciding digest is the retired generation's, or
  the spec declares no digest at all, or the tombstone cannot be read. The
  orchestrator logs an `[alert]`, and the spec is not built or registered.

A malformed digest in a spec stops the orchestrator at start.

## Retiring `drosophila_banc_0` (the placeholder)

1. **Move the web UI's copy aside first.** A web UI that predates
   `retired_networks` still steps and saves its own copy of the
   placeholder. Pause the `drosophila_banc_0` workspace in the web UI.
   Then move
   `runtime/users/system/workspaces/drosophila_banc_0/latest.snapshot.json`
   aside, renaming it rather than deleting it (for example with
   `mv -n latest.snapshot.json latest.snapshot.json.placeholder`), so
   that the placeholder cannot be restored from it.
2. **Retire it.** With `NM_ORCHESTRATOR_BEARER_TOKEN` in the environment,
   as above:

   ```bash
   aarnn_rust \
     --orchestrator-addr http://<orchestrator>:50051 \
     --cluster-control-network drosophila_banc_0 \
     --cluster-control-action retire \
     --cluster-control-reason "placeholder, not the BANC connectome (18,189 neurons, zero recurrent weights); backups archived on cpu-b"
   ```

3. **Check the result.** The reply names the backup used and the
   tombstone, and `GetSystemStatus` lists `drosophila_banc_0` in
   `retired_networks`.

The placeholder's spec does not declare the BANC source hashes. When the
real connectome ships under the same id, its fleet spec must carry
`source_sha256` and `prepared_sha256`. Without them it stays retired.

Until then, do not roll the orchestrator back past this release.

### Rolling back past this release

A release without retire support does not read `retired.json`. A worker
that still reports a retired network registers it again under that release,
which starts a new catalog at sequence 1 in the same directory. That
release places backup files with a plain rename, so its `b<seq>-l<layers>`
files replace the retired generation's files of the same names, and its
pruning then deletes them.

So, **before** any rollback to a release without retire support, move each
retired network's directory into the archive, with the orchestrator
stopped:

```bash
cd owner-backups
stamp=$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p _retired
mv -n <network> "_retired/<network>-$stamp"
# mv -n can skip without an error: check that it moved.
test ! -e <network> && test -d "_retired/<network>-$stamp" && echo moved
```

Do not roll back until each one prints `moved`. After the rollback, pause the
network again: a worker that reports it registers it afresh.

When you roll forward again, the network is not retired, because its
tombstone is in the archive. Retire it again. Alternatively, before the
first start, move its directory back with the same `mv -n` and check, but
only if the old release did not create a new directory under that name.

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
[security] UpdateNetwork stop of network "net" from 192.0.2.30:40000 (node id header "cpu-c") without a valid control bearer (missing): accepted (audit only, not enforced yet); ...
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
- `_retired` is reserved as a directory name under the backup root. A
  network id that would map to it, such as `_retired` or `#retired`, gets
  the directory `__retired` instead.
- Tombstones live in the backup store. An orchestrator without
  `NM_OWNER_BACKUP_DIR`, or one whose store cannot be opened or listed,
  logs an `[alert]` at start, because it cannot enforce retired networks:
  a worker reporting one registers it again. A `retired.json` that cannot
  be read, including a dangling link, still retires its network.
- To undo a retire, do it by hand. The backups next to the tombstone are
  intact.
  1. Stop the orchestrator.
  2. Copy the backups the tombstone names (its `restore_points`)
     somewhere safe. Once the network is no longer retired, they lose
     their protection from pruning.
  3. Rename `retired.json` in place, without replacing a file. Do this
     before the catalog: an orchestrator that starts with `retired.json`
     and `catalog.json` side by side renames the catalog again.

     ```bash
     cd owner-backups/<network>
     stamp=$(date -u +%Y%m%dT%H%M%SZ)
     mv -n retired.json "retired.json.undone-$stamp"
     test ! -e retired.json && test -e "retired.json.undone-$stamp" && echo moved
     ```

  4. Put the catalog back without replacing one that is there, by linking
     it and then removing the old name:

     ```bash
     ln catalog.retired.json catalog.json && rm catalog.retired.json
     ```

     `ln` refuses when `catalog.json` already exists, for example one a
     rolled-back release started. Then decide by hand which catalog to
     keep. `mv -n` also never replaces a file, but some versions of it
     skip without an error, so check that `catalog.retired.json` is gone
     if you use it.
