# Fly networks from the connectome (milestone M4)

The import reports, tables and label files of the two biomimetic fly networks
(`docs/execplans/biomimetic-drosophila.md`, M4). The networks themselves are
not in git (`network_*.json` is ignored); regenerate them with the commands
below and check the SHA-256 in the report.

| | BANC v888 (female, slot 06) | male CNS v1.0 (male, slot 09) |
|---|---|---|
| Network file | `network_drosophila_banc_bio.json` | `network_drosophila_malecns_bio.json` |
| Size, SHA-256 | 327,449,767 B, `04896f28…a2c5c8c9` | 332,970,099 B, `ada0eef5…024ed6fd` |
| Sensory channels (inputs) | 498 (9,878 afferents) | 502 (6,810 afferents) |
| Hidden cells | 12,006 | 12,007 |
| Output MNs | 727 | 764 |
| Weight entries (H→H, S→H, H→MN) | 603,467 / 39,639 / 77,200 | 1,080,464 / 46,669 / 102,475 |
| Largest \|w\| (H→H, S→H, H→MN) | 41.9 / 79.5 / 35.7 | 93.9 / 193.6 / 50.5 |

Sources: BANC v888 (Bates et al. 2026, Nature 656:957–970,
doi:10.1038/s41586-026-10735-w; data doi:10.7910/DVN/7WTH1N) and the male CNS
v1.0 (Berg et al. 2026, Cell 189(18):5504–5526, doi:10.1016/j.cell.2026.08.015),
both CC BY 4.0. Derived tables, research use. The sensory channels are the M3
contract `drosophila_senses_v1`
(`docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv`, 322 rows,
as of commit 31144050 on `feat/fly-m3-senses`, SHA-256
`01ac43165fdcd039f50de691821f277f972020f33cfc643bcce4c32b8b1d53a2`). M3's table
is authoritative: if it changes, rerun the two `bio` commands below. The rows
whose connectome class is shared, weak or missing are listed in the ExecPlan
Surprises (M4).

## Files

- `banc_bio.report.json`, `malecns_bio.report.json`: the import report (schema
  `aarnn-fly-bio-import-report-v1`): the config, source files with SHA-256,
  counts by class, exclusions with reasons, the edge tally, and the checks
  (devices, MN premotor retention, DN paths, pathways).
- `banc/`, `malecns/`:
  - `mn_outputs.csv`: one row per output MN: label, ids, muscle (BANC
    peripheral target), action, body DOFs, model muscle units, class,
    confidence and source, and its input synapses (all, kept, premotor,
    direct sensory dropped, below the edge threshold).
  - `sensory_inputs.csv`: one row per channel: label, group, organ, device,
    the afferent body ids and types dealt to it, whether it shares an
    afferent, and its kept targets.
  - `dn_paths.csv`: every descending neuron and its hops to the nearest MN.
  - `channel_labels.json`: the `connectome_labels` block (sensory and output
    node labels, contracts) for the controller's `channel_labels`.
- `malecns_r1r6/`: the male CNS R1–R6 completion by lamina cartridge
  (reconstruction, not connectome; see the ExecPlan, D43).

## Regenerate

Connectome files (copied read-only from the qc01 archive):
`~/.cache/aarnn-assets/connectomes/banc_v888/` and
`~/.cache/aarnn-assets/connectomes/male_cns_v1.0/` (see each `SOURCE.md`).

```bash
I=target/release/aarnn-connectome-import   # cargo build --release -p aarnn-connectome-import
A=~/.cache/aarnn-assets/connectomes
C=docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv
D=docs/research/drosophila-network-m4-2026-12-14
$I bio --config configs/connectome/drosophila_banc_bio.toml --kind banc \
  --meta $A/banc_v888/banc_888_meta.feather \
  --edges $A/banc_v888/banc_888_edgelist_simple_v3.feather \
  --channels $C --out network_drosophila_banc_bio.json \
  --report $D/banc_bio.report.json --tables $D/banc
$I bio --config configs/connectome/drosophila_malecns_bio.toml --kind male-cns \
  --meta $A/male_cns_v1.0/body-annotations-male-cns-v1.0-minconf-0.5.feather \
  --nts $A/male_cns_v1.0/body-neurotransmitters-male-cns-v1.0.feather \
  --edges $A/male_cns_v1.0/connectome-weights-male-cns-v1.0-minconf-0.5-significant-only.feather \
  --xref-banc $A/banc_v888/banc_888_meta.feather \
  --channels $C --out network_drosophila_malecns_bio.json \
  --report $D/malecns_bio.report.json --tables $D/malecns
$I malecns-r1r6 \
  --annotations $A/male_cns_v1.0/body-annotations-male-cns-v1.0-minconf-0.5.feather \
  --weights $A/male_cns_v1.0/connectome-weights-male-cns-v1.0-minconf-0.5-significant-only.feather \
  --out $D/malecns_r1r6
```

Each import takes 15–30 s (BANC) or 45–55 s (male CNS) and under 0.7 GB on
the laptop. The output is deterministic: the same inputs give the same SHA-256.

The network files switch off the runner maintenance that would rewrite the
imported synapses: the Dale pass and row scaling, plasticity and bouton-based
neuron removal (ExecPlan D44, D47, D48). Growth and neuromodulation stay on.
Check a network with
`runner_step_bench --snapshot <file> --steps 900 --sign-check` (features
`growth3d,morpho`): every imported synapse should keep its sign and value.
