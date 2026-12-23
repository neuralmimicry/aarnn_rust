# AMES hub: working circuits only, storage retention and usefulness ranking

The owner's objective for AMES (10 Dec 2026): use hardware circuits as far as possible to emulate AARNN networks, so that AGI can emerge. The metrics show whether the circuits on the way are practical, possible, efficient, effective and lowest cost. Many software and hardware combinations will fail along the way. Three rules follow, and the AMES hub (`crates/aarnn-ames-web`) enforces them:

1. **Only working circuits leave AMES.** The rest of the NeuralMimicry infrastructure gets only working circuits. Failing, partial and rule-breaking circuits stay inside AMES, where people and the search can still study them.
2. **Storage is finite.** AMES measures the bytes its circuit permutations and logs take. It prunes only when storage pressure is tight, and then the worst circuits go first. A poor circuit may still contribute most in a later permutation, so nothing is pruned without pressure.
3. **The circuit table is ordered by usefulness.** The order is spread across circuit types and kernels, so every type and kernel shows its best circuits early.

None of this changes the engine's biology, the two verdicts, their thresholds, the discovery ranking or any existing metric. Every new metric is additive. The usefulness score is a new metric, labelled **PROPOSED** wherever it appears.

## 1. Working circuits

### What "working" means

A circuit is working for a use when it passes the verdict that use needs on every held-out instance and breaks no design rule. Only existing fields decide this. The shared definition is `aarnn_fpaa_orchestrator::working`, used by the hub and by consumers alike.

| Use | Kernel design (discovery digest) | Circuit provenance record (FPAA rhythm) |
|---|---|---|
| `functional` | `functional_pass == devices`, `violations == 0`, `devices > 0` | The provenance log's own acceptance: the layer was healthy, `abs(error_vs_requested_pct) <= tolerance_pct`, and `reward > (previous_best or baseline_reward) + margin`, with a valid measured frequency |
| `biological` (biomimetic use) | `biological_pass == devices`, `violations == 0` | Never: a sine oscillator has no biological verdict (fidelity is not established) |
| `hardware` (physical FPAAs, fabrication) | As `functional`, and hardware-validated: never true for a SIMULATED digest today | As `functional`, and `substrate == fpaa_hardware` (measured on a chip) |
| `hardware_biological` | As `biological`, and hardware-validated | Never |

Notes:

- A digest is always SIMULATED, so no kernel design counts as hardware-validated by itself. Nothing yet links a measured provenance record to the digest candidate it realises (see open items).
- The functional use is the default everywhere. A caller asks for another use with `use=`.
- The orchestrator's catalogue applies the same rule to kernels. When the board is physical, `select()` places a kernel on an FPAA only if its catalogue status is `Measured` (on a chip). Simulated boards may still try unmeasured kernels, and those never count as hardware evidence.

### Where circuits leave AMES, and the gate on each

| Path | Consumer | Gate (default) | Internal view |
|---|---|---|---|
| `GET /api/ames/v1/discovery/best` | Node orchestrators (`working::fetch_best_known`) | `use=functional`. For each kernel, context and device, the best-ranked candidate that is working for the use. Groups with none are left out and listed in `withheld`, with reasons. `hardware` entries are measured circuits working for the hardware form of the use, and each carries its `evidence`. | `include=all` (labelled "NOT for deployment") |
| `GET /api/ames/v1/discovery/fronts` | Research and planning | Lists working candidates only. Counts always cover every candidate. | `include=all` |
| Discovery promotion, and the hardware windows that only promotions ask for | Operators, Conductor | Explicit `working::design_working(functional)`. Each promotion records `working_for`. | none |
| `GET /api/ames/v1/circuits` | Anyone listing circuits | Records working for `use` (`functional`) | `include=all` |
| `GET /circuits/{id}`, `/netlist`, `/waveforms`, `/comparison` | Consumers of one circuit | 409 `not_working` with `reasons`, unless working for `use` | `include=all` |
| `GET /circuits/{id}/pcb`, `/pcb.svg`, `/pcb.kicad.net`, `/bom` | Fabrication (a physical deployment) | The hardware form of `use` (`hardware` by default; `use=functional` does not unlock it) | `include=all` |
| `GET /api/ames/v1/capacity`: `alternative_circuits` and the `alternative_circuit` recommendations | Operators, nodes | The alternative must be working (functional) | none |
| `GET /api/ames/v1/capacity`: `pcb_candidates` and `dedicated_pcb` | Fabrication | The circuit in use must be working for `hardware` | none |
| `GET /api/ames/v1/usefulness` | Anyone | Working circuits (for `use` when given) | `include=all` |
| Orchestrator `select()` | The node itself | Physical FPAAs take only kernels with status `Measured` | none |

Paths that carry no AMES design: the pool board registry, the record push (`POST /circuits`), gateway operations, `src/fpaa.rs` manifests and `fpaa_link` replay. Ingest still accepts every valid record, because poor circuits are kept for later permutations. They simply never leave AMES.

**Defence in depth.** A consumer never trusts the hub's labels. Before it uses an entry, `working::accept_best_known(body, use)` recomputes the verdict from the numbers given with that entry: `devices`, `functional_pass`, `biological_pass` and `violations` for designs, and the record `evidence` for hardware circuits. It refuses entries with missing counts, a SIMULATED digest that claims hardware validation, and anything that fails. `fetch_best_known(hub, token, use, timeout)` fetches the list (blocking, capped at 4 MiB) and applies that check.

The GUI is the AMES-internal view. It asks for `include=all` everywhere. For each circuit it shows what a consumer would get for each use, as a "consumer gate" with the reasons for any refusal.

## 2. Usefulness (PROPOSED)

The score is the weighted mean of five axes. Each axis lies in `[0, 1]` and is built from fields that already exist. It orders the circuit table and decides which circuits storage pruning drops first. It never changes a verdict, a threshold or the discovery ranking.

`margin(r) = 1 / (1 + r)`: 1 at no error, 0.5 at the threshold, towards 0 far beyond it.

| Axis | Kernel design (digest candidate) | Provenance record (rhythm circuit) |
|---|---|---|
| possible | 0 if any violation or no devices, else `0.35 f + 0.35 b + 0.3 hw`. `f` and `b` are the functional and biological pass fractions; `hw` is 1 when hardware-validated. | `0.35 c + 0.3 hw`. `c` is the fraction of the three acceptance checks passed (healthy, within tolerance, beats the bar); `hw` is 1 for `fpaa_hardware`. |
| effective | `0.75 margin(worst_ratio_max) + 0.25 margin(worst_ratio_median)` | `margin(abs(error) / tolerance)` |
| practical | `1 / (1 + host_io / 4)`, halved when `per_chip == 0` (does not fit a chip) | `1 / (1 + 0 / 4)` (free running), halved when the CAB clock is unknown |
| efficient | `0.7 p/(p+2) + 0.3 / (1 + opamps / 8)`, where `p = per_chip` | the same, with `p = 1` (one oscillator per chip) and the op-amps of the SPICE equivalent |
| lowest cost | `0.5 p/(p+1) + 0.5 bom`. `bom` is 0.5 (unknown) for designs. | the same, with `bom = 1 / (1 + GBP / 20)` from the record's BOM |

The default weights are possible 0.30, effective 0.30, practical 0.15, efficient 0.15 and lowest cost 0.10. Set them with `AMES_USEFULNESS_WEIGHTS=possible=0.3,effective=0.3,practical=0.15,efficient=0.15,cost=0.1`. Axes left out keep their default. Weights must not be negative, and at least one must be positive. The score is rounded to 1e-6.

### Circuit types and the interleaved order

- The circuit type of a record is the circuit the catalogue gives its kernel: `sine_oscillator` for `fpaa_rhythm`.
- The circuit type of a design is the first `/` part of the candidate name. For example, `split/u-on-chip/16-bit/synced` is `split`.

The default order (`sort=usefulness`) is a two-level fair-share merge:

1. Within each kernel, the circuits of each type are sorted by usefulness, and the types are merged round-robin. Each round takes the best remaining circuit of every type and orders that round by score.
2. The kernels' lists are merged in the same round-robin way.

So the first rows are the best circuit of every kernel, then the second best of each, and so on. Within a kernel, every circuit type appears before any type repeats. Ties break by id. The response also gives each row's `rank` and its `kernel_rank` (its place in its kernel's own usefulness order).

`sort=global` gives one list by usefulness, and `sort=newest` gives newest first. You can filter by `kernel`, `type` and `kind` (`record` or `design`).

The same order applies to `GET /circuits`, which returns records only and keeps its array shape. Use `sort=newest` there for the old order.

## 3. Storage

### Accounting

A background pass runs every `AMES_STORAGE_INTERVAL_S` (default 300 s), plus one after the first scan. It runs on a blocking worker, with at most one pass at a time, and never on a request path. It walks four areas without following links, stopping after 200,000 files:

| Area | What | Pruned? |
|---|---|---|
| `store` | `<id>.json` records (`record`), `<id>.cir` netlist copies (`netlist`), `index.jsonl` (`index`) | records and netlist copies only |
| `discovery` | `<work dir>/<task>/`: `job.log` and other logs (`log`), `out/report.json` (`genome`), `out/digest.json` (`digest`), `out/summary.md` (`summary`) | yes |
| `import` | hand-made runs in `AMES_DISCOVERY_IMPORT_DIRS` | never (not AMES's) |
| `state` | `discovery.json`, `fleet.json` (`state`), `storage-audit.jsonl` (`log`) | never |

Bytes and file counts are reported by area, kind, category (`circuits`, `logs`, `state`, `other`) and kernel. Waveforms, PCB layouts, SVGs and BOMs are never written to disk: they are bounded in-memory caches, regenerated on demand.

### Pressure

- Free space comes from statvfs(3) on the filesystems that hold the store and the discovery work directory (or their nearest existing ancestors). The state directory is shown too, but it cannot be relieved, so it does not count.
- Pressure is **tight** when one of those filesystems has less than `AMES_STORAGE_TIGHT_FREE_PCT` free (default 10 %), or when the bytes AMES owns exceed `AMES_STORAGE_QUOTA_BYTES` (optional).
- Once tight, pruning goes on, across passes, until every such filesystem has `AMES_STORAGE_TARGET_FREE_PCT` free (default 15 %, hysteresis), and the owned bytes are within `AMES_STORAGE_QUOTA_TARGET_PCT` of the quota (default 90 %).
- Within a pass, the bytes freed are counted per filesystem, so a statvfs that lags (NFS) does not over-prune.
- With no tight pressure, and no episode under way, nothing is deleted.

### Pruning policy

Under pressure, a pass takes the prunable circuits worst-first by usefulness (PROPOSED). Ties break by area, then id. It works in two phases:

1. **Regenerable heavy artefacts first:** logs, summaries and netlist copies. These go from the worst circuit upwards before any record or genome.
2. **Then records and genomes:** a store record (its `.json`), or a discovery run's `report.json` and `digest.json`.
   - A pruned discovery result stays in the discovery state with a `pruned` marker (`unix_s`, `bytes`, `files`), so it still ranks and is never run again.
   - A pruned store record leaves the store.

A pass deletes at most `AMES_STORAGE_MAX_ACTIONS` files (default 1000). It deletes only regular files inside the store or work directory, never across a link or a `..`. It removes run directories that end up empty.

The following are **never pruned**:

| Guard | What |
|---|---|
| `hardware` | Any `fpaa_hardware` record: a measurement made on a chip, which cannot be regenerated without a hardware window |
| `working` | A record working for any use; a run with any working design |
| `promoted` | A run whose design was promoted to best-known |
| `active` | A run whose task is still open (queued, submitted or running) |
| `recent` | Anything written within `AMES_STORAGE_GRACE_S` (default 3600 s), which may still be in use |
| `kernel_minimum` | The `AMES_STORAGE_KEEP_PER_KERNEL` (default 5) most useful circuits of every kernel |
| `type_minimum` | The `AMES_STORAGE_KEEP_PER_TYPE` (default 2) most useful circuits of every circuit type of every kernel |

Also never pruned:

- A store file the hub cannot read.
- The genomes and digests of a run that no result links to. Only that run's logs may go.

Every action is written to `<state dir>/storage-audit.jsonl` (rotated at 8 MiB to `.1`). Each entry records when, the action (`delete_artefact`, `delete_record`, or `would_...` in a dry run), the area, the circuit, the kernel, the path, the kind, the bytes, the circuit's usefulness and why. Each pass emits the SSE event `storage` (`pass` or `pruned`).

`AMES_STORAGE_PRUNE=dry_run` audits what would go and deletes nothing. `off` only measures.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `AMES_USEFULNESS_WEIGHTS` | `possible=0.3,effective=0.3,practical=0.15,efficient=0.15,cost=0.1` | Usefulness weights (PROPOSED) |
| `AMES_STORAGE_INTERVAL_S` | 300 | Storage pass period (10 to 86400) |
| `AMES_STORAGE_PRUNE` | `on` | `on`, `dry_run` or `off` |
| `AMES_STORAGE_TIGHT_FREE_PCT` | 10 | Tight below this free percentage |
| `AMES_STORAGE_TARGET_FREE_PCT` | 15 | Hysteresis target; must be at least the tight value |
| `AMES_STORAGE_QUOTA_BYTES` | unset | Optional quota on the bytes AMES owns (`20G`, `512M`, ...) |
| `AMES_STORAGE_QUOTA_TARGET_PCT` | 90 | Prune to this share of the quota |
| `AMES_STORAGE_KEEP_PER_KERNEL` | 5 | Most useful circuits kept per kernel |
| `AMES_STORAGE_KEEP_PER_TYPE` | 2 | Most useful circuits kept per circuit type |
| `AMES_STORAGE_MAX_ACTIONS` | 1000 | Deletions per pass at most |
| `AMES_STORAGE_GRACE_S` | 3600 | Files newer than this are never pruned |
| `AMES_DISCOVERY_MAX_RESULTS` | 2000 | Results kept in the discovery state. Beyond it, the least useful non-working, unpromoted results leave the state, and their files stay until storage pressure. |

## Endpoints

- `GET /api/ames/v1/usefulness?include=&use=&sort=&kernel=&type=&kind=&limit=` returns the circuit table: every record and design, with `usefulness` (score, axes, `PROPOSED`), `working_for`, `circuit_type`, `rank` and `kernel_rank`. It also gives totals per kernel and type, the weights and the order.
- `GET /api/ames/v1/storage` returns the configuration, the last pass (accounting, pressure before and after, actions, protections), the recent audit (the last 200), the counters and the policy.
- The gate parameters (`include=all`, `use=`) on the paths in section 1.

## Metrics (additive)

| Metric | Labels | Meaning |
|---|---|---|
| `ames_storage_ready` | | 1 once a pass has run |
| `ames_storage_bytes`, `ames_storage_files` | `area`, `kind`, `category`, `kernel` | Accounting |
| `ames_storage_category_bytes` | `category` | circuits, logs, state, other |
| `ames_storage_owned_bytes` / `ames_storage_quota_bytes` | | What a quota counts / the quota |
| `ames_storage_accounting_truncated` | | The walk hit its file cap |
| `ames_storage_fs_size_bytes`, `_avail_bytes`, `_free_ratio` | `area` | statvfs per area |
| `ames_storage_pressure_tight` | | 1 when tight |
| `ames_storage_pruning` | | 1 while an episode is under way |
| `ames_storage_protected` | `guard` | Circuits protected in the last pass |
| `ames_storage_pruned_bytes_total` | `kind` | Bytes deleted since start |
| `ames_storage_prune_actions_total` | `action` | Deletions since start |
| `ames_storage_last_pass_unix_s` | | When the last pass ran |
| `ames_circuit_usefulness_best` | `kernel`, `circuit_type`, `label="PROPOSED"` | Best usefulness |
| `ames_circuits_held` | `kernel` | Circuit permutations held |
| `ames_circuits_working` | `kernel`, `use` | Circuits working for each use (only these leave AMES) |

## GUI

- **Circuits** lists every circuit permutation (records and kernel designs) in the interleaved usefulness order. Each row shows its kind, kernel and rank in the kernel, circuit type, substrate, usefulness (PROPOSED; hover for the axes), the uses it is working for (or "not working", with the reasons) and whether it was promoted or pruned. You can filter by order, kernel, type, kind, working, substrate and search.
- **A circuit's page** shows the consumer gate for each use.
- **Discovery** shows every candidate, with a "Working for" column.
- **Storage** shows the pressure, filesystems, bytes by category, kind and kernel, protections, the pruning audit and the full accounting.

## Open items

- **No link from a measured record to its design.** No field links a hardware provenance record to the digest candidate it realises, so no kernel design is hardware-validated yet. A HIL window's record could carry `result_id` and `candidate`. That is a schema change for the owner to agree.
- **Nothing in the repository pulls `/discovery/best` yet.** `working::fetch_best_known` is ready for the node-side puller.
- **The weights are a proposal.** Tune them from evidence; changing them only reorders the table and the pruning.
