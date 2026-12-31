# Fly networks from the connectome (milestone M4)

The import reports, tables and label files of the two biomimetic fly networks
(`docs/execplans/biomimetic-drosophila.md`, M4). The networks themselves are
not in git (`network_*.json` is ignored); regenerate them with the commands
below and check the SHA-256 in the report.

| | BANC v888 (female, slot 06) | male CNS v1.0 (male, slot 09) |
|---|---|---|
| Network file | `network_drosophila_banc_bio.json` | `network_drosophila_malecns_bio.json` |
| Size, SHA-256 | 327,433,112 B, `97900937…592876c1` | 332,965,833 B, `3e2fb6f7…3597a34f` |
| Sensory channels (inputs) | 498, 496 with afferents (9,757 afferents) | 502, 493 with afferents (6,528 afferents) |
| Hidden cells | 12,006 | 12,007 |
| Output MNs | 727 | 764 |
| Weight entries (H→H, S→H, H→MN) | 603,717 / 37,202 / 77,215 | 1,081,920 / 43,939 / 102,487 |
| Largest \|w\| (H→H, S→H, H→MN) | 41.9 / 79.5 / 35.7 | 93.9 / 160.0 / 50.5 |

Sources: BANC v888 (Bates et al. 2026, Nature 656:957–970,
doi:10.1038/s41586-026-10735-w; data doi:10.7910/DVN/7WTH1N) and the male CNS
v1.0 (Berg et al. 2026, Cell 189(18):5504–5526, doi:10.1016/j.cell.2026.08.015),
both CC BY 4.0. Derived tables, research use. The sensory channels are the M3
contract `drosophila_senses_v1`
(`docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv`, 322 rows,
as of commit 726ba7d1, PR #148, with M3's typed selectors of D50; SHA-256
`6ecb969868227866a02597b71f0b986d810feb35b7f67ba340616f5d6d6556bf`). M3's table
is authoritative: if it changes, rerun the two `bio` commands below. The rows
whose connectome class is shared, weak or missing are listed in the ExecPlan
Surprises (M4) and in M3's D50.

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

Connectome files (copied read-only from the cpu-b archive):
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
neuron removal (ExecPlan D51, D54, D55). Growth and neuromodulation stay on.
Check a network with
`runner_step_bench --snapshot <file> --steps 900 --sign-check` (features
`growth3d,morpho`): every imported synapse should keep its sign and value.
