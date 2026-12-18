# C. elegans sources: Busbice 2014 against Cook 2019 (18 Dec 2026)

The worm network (`scripts/build_celegans_network_json.py`) takes its
chemical synapses from Busbice 2014 (`celegans.py`, sha256 `f20b6661…`).
Its electrical synapses come from Cook et al. 2019, the hermaphrodite edge
list distributed with OpenWorm c302 (`herm_full_edgelist.csv`, sha256
`142693f1…`). This note compares the two sources and records what the
network now keeps.

## Counts

| | Busbice 2014 (`celegans.py`) | Cook 2019 (c302 edge list) |
|---|---|---|
| Neurons | 302 (300 with synapses, plus CANL/CANR added) | 300 (no CANL/CANR) |
| Other cells | 95 body-wall muscles and MVULVA as targets | 142 muscles (95 body-wall, 20 pharyngeal, 9 marginal cells, 16 vulval/uterine, anal, sphincter), plus hypodermis and intestine |
| Neuron → neuron (chemical) | 3,126 pairs, weight 8,341 | 3,638 pairs, weight 20,589 |
| Neuron → muscle (chemical) | 563 pairs (552 body-wall), weight 2,158 | 1,013 pairs (924 body-wall), weight 6,068 |
| Electrical, neuron–neuron | not separated from chemical | 1,080 pairs, 4,315 contacts (13 self-listings excluded) |
| Electrical, other cells | none | 265 pairs, 2,018 contacts |

The two sources weight synapses differently. On the 2,076 neuron pairs that
both sources list, Cook's weight is 2.0 times Busbice's (median), so the
weight totals cannot be compared directly. The pair counts can.

## What Cook 2019 adds that the network loses

1. **Chemical wiring.** Cook lists 1,562 neuron → neuron chemical pairs that
   Busbice lacks, and 562 neuron → body-wall-muscle pairs that Busbice lacks.
   Busbice lists 1,050 neuron pairs and 190 body-wall-muscle pairs that are
   not chemical pairs in Cook.
2. **Gap junctions counted twice (likely).** 596 of the 1,050 Busbice-only
   pairs are gap-junction pairs in Cook. Busbice appears to list electrical
   contacts as directed synapses. The network then holds such a pair twice:
   once as a chemical synapse from `celegans.py` and once as a gap junction
   from Cook.
3. **Cells the network does not hold.** These are the pharyngeal muscles and
   marginal cells, the vulval/uterine and anal/sphincter muscles, the
   hypodermis and the intestine. They carry:
   - chemical synapses: 68 neuron → pharyngeal muscle pairs (584), 16 neuron →
     vulval/uterine muscle pairs (66), 25 neuron → hypodermis pairs (347) and
     5 neuron → intestine pairs (15);
   - 265 electrical pairs, listed below.

The branch `celegans-gnat` (not merged) already builds a whole-Cook network.
`celegans_gnat prepare` writes Cook's chemical wiring in the `celegans.py`
format, and the same builder then adds Cook's electrical synapses. Points 1
and 2 are fixed by building from that file instead of Busbice's. That changes
the network's dynamics, so it is a decision for the owner, not an import
default.

## Electrical synapses now kept

Before this branch, every electrical record with a non-neuron endpoint was
dropped (`excluded_records.non_neuron_endpoint`, 530 records). The builder
now keeps the junctions of the network's own output cells:

| Category | Pairs | Contacts | In the network |
|---|---|---|---|
| neuron–neuron | 1,080 | 4,315 | `w_gap` (unchanged) |
| neuron–body-wall muscle | 3 | 5 | `w_gap_out[0]` (outputs × neurons) |
| body-wall muscle–body-wall muscle | 96 | 1,427 | `w_gap_out[1]` (outputs × outputs) |
| neuron–hypodermis | 55 | 312 | accounted, not simulated |
| neuron–pharyngeal muscle | 23 | 36 | accounted, not simulated |
| pharyngeal muscle and marginal cell (among themselves) | 54 | 110 | accounted, not simulated |
| neuron–vulval/uterine muscle | 4 | 8 | accounted, not simulated |
| vulval/uterine muscles (among themselves) | 24 | 96 | accounted, not simulated |
| anal/sphincter muscle and intestine | 6 | 24 | accounted, not simulated |

`connectome_labels.electrical_synapses.ledger` holds this table. The
builder fails unless the ledger accounts for every source pair (1,345).

The muscles stay output units. The runtime solves the readout layer and the
output cells as one implicit (backward-Euler) electrical system, so
current flows between neurons and muscles and between neighbouring
muscles. Conductance is contacts × the neurons' unit (0.025); no separate
measurement exists for muscle junctions.

## Runtime fixes on the same branch

- **Junctions follow growth.** Before this branch, the runtime skipped every
  connectome gap junction of a layer once growth changed that layer's size.
  Growth is on by default, so the junctions switched off after the first
  added or pruned cell. The routes now drop a removed cell's junctions and
  re-index the rest. Appended cells start with no junctions.
- **Saved snapshots keep the junctions.** A snapshot's `w_gap` is now
  rebuilt from the routes. Before, it came from the dense matrix, which was
  stale after growth and empty on a distributed shard (shards drop it after
  import), so snapshots saved there lost every gap junction.

The deployed `network_celegans.json` is unchanged. A network built from this
branch differs from one built from `main` only in `w_gap_out` and
`connectome_labels.electrical_synapses`.

## Cook 2019 whole-animal build (`--chemical-source cook`)

`scripts/build_celegans_network_json.py --chemical-source cook` takes the
chemical synapses from the same Cook edge list. It uses the same rules as
the `celegans-gnat` branch:

- names are normalised (`DA01` → `DA1`);
- body-wall muscles map to `MDL/MDR/MVL/MVR01-24`, and `vm1`/`vm2` to `MVULVA`;
- neuromuscular synapses of the 26 GABAergic neurons are negative;
- neuron-to-neuron signs follow `--polarity`.

The neuron set is still the 302 of `celegans.py`, and the outputs are the
body's 96 muscles. The build fails if Cook's targets differ from those 96.
Electrical synapses are unchanged (above). The default stays
`--chemical-source busbice`, which builds the deployed network; that build's
matrices are bit-identical to before.

The chemical ledger is in `connectome_labels.chemical_synapses.ledger`.
There are 4,681 records and 27,019 synapses. The build fails unless the
ledger accounts for every synapse.

| Category | Pairs or records | Synapses | In the network |
|---|---|---|---|
| neuron → neuron | 3,638 pairs | 20,589 | `w_hh_rec` |
| neuron → muscle | 928 pairs (924 body-wall, plus MVULVA) | 5,443 | `w_out` |
| neuron → pharyngeal muscle | 68 records | 584 | accounted, not simulated |
| neuron → hypodermis | 25 records | 347 | accounted, not simulated |
| neuron → pharyngeal marginal cell | 5 records | 41 | accounted, not simulated |
| neuron → intestine | 5 records | 15 | accounted, not simulated |

Compared with the Busbice pairs (`busbice_2014_comparison`, directed pairs
including neuromuscular junctions):

- Busbice has 3,689 pairs and Cook 4,566; 2,442 are shared.
- 2,124 pairs are in Cook only.
- 1,247 pairs are in Busbice only:
  - 593 directed pairs (380 cell pairs) are Cook gap junctions. In this
    build they exist once, as gap junctions only. In the Busbice build they
    were chemical synapses and gap junctions at the same time.
  - The other 654 are not in Cook at all.

The unit per synapse is 1/71 (Cook's largest pair count), against 1/37 for
Busbice. Cook counts synapses in serial sections, so its weights run about
twice Busbice's.

An open-loop check of 300 steps (`runner_step_bench`, seed 7) shows the
network loads and runs:

| Build | Hidden layer | Muscles |
|---|---|---|
| Cook | 8.1 Hz | 90.8 Hz |
| Busbice, with muscle gaps | 6.8 Hz | 37.0 Hz |

The muscles receive 2.5 times the neuromuscular synapses, so the gains
need recalibrating before any behaviour comparison. The `celegans-gnat`
study's closed-loop crawl used its own build.

## Default source from 18 Dec 2026

The owner decided on 18 Dec 2026: "yes, switch C. elegans to Cook 2019".
Cook 2019 is now the default (`--chemical-source cook`). Busbice stays
available as `--chemical-source busbice`, only to reproduce earlier
results.

- **Dataset:** Cook, S. J. et al. (2019). Whole-animal connectomes of both
  Caenorhabditis elegans sexes. *Nature* 571, 63-71,
  doi:10.1038/s41586-019-1352-7. Only the adult hermaphrodite is used, as
  `herm_full_edgelist.csv` from OpenWorm c302
  (`c302/data/herm_full_edgelist.csv`, sha256 `142693f1…`). The male
  connectome from the same paper is not imported.
- **Licence:** the edge list carries no licence of its own. The data are
  the paper's supplementary tables, redistributed in the c302 repository.
  This is treated as research use. The terms must be confirmed before the
  data ship in a commercial product (the hosted-brain subscription).
- **Muscles in Cook that the network does not hold.** These are the 22
  pharyngeal muscles, the 8 uterine muscles, the anal and sphincter
  muscles, and the separate vulval muscle cells: `vm1`/`vm2` are merged
  into the single `MVULVA` output inherited from Busbice. Making each of
  them an output unit needs new body outputs, which changes the Webots
  24/96 and MuJoCo 48/96 contracts. Their synapses and junctions are
  ledgered as accounted, not simulated, until the bodies get those muscles.

## Regenerated network files (18 Dec 2026)

Both files were built from Cook with the default options, from the
repository root. They are gitignored, so the hashes below identify them.

| File | Build | Contract | Size (bytes) | sha256 |
|---|---|---|---|---|
| `network_celegans.json` | defaults | MuJoCo 48/96 | 5,087,499 | `12fe68cc922d5305b084a563e93aa4883557a107c623e270981d2395344c31f3` |
| `network_celegans_webots.json` | `--no-proprioception` | Webots 24/96 | 4,934,752 | `886d9904fbbbf28bfe49bdc6af9d46c5fac3924258bb4dd4592281b46ee7e6d3` |

Both hold 302 hidden neurons, 4,566 chemical edges (268 inhibitory) and
1,080 neuron gap-junction pairs. Each also has `w_gap_out`: 96×302
neuron-muscle and 96×96 muscle-muscle coupling.

Checked against the deployed files (`ddf2becb…` and `12731f1b…`):

- **Unchanged:** `sensory_nodes` (48 and 24 names), `output_nodes` (96, same
  order), `hidden_nodes` (302), `w_in`, `p_in` and `w_gap`.
- **Changed:** `w_hh_rec`, `w_out` and their masks change with the source.
- **Motor neurons:** 159 instead of 126. Cook lists 33 more neurons that
  synapse onto body-wall muscle.
- **No change from Cook in `net`:** the `net` block (`aarnn_bio`,
  `neuron_types`) is the same as a Busbice build from this branch. The
  differences from the deployed files are explicit graded defaults
  (`graded_enabled: false`) added to the builder on main after those files
  were made.

The launcher's own checks in `scripts/run_multi_robot_webots.sh` pass on
the Webots file: `celegans_network_valid`, `celegans_config_matches_sensory`
and `celegans_sensor_alignment_matches_proto`. `build_webots_celegans_assets.py`
was run on the new and deployed files:

- `CelegansRobot.proto` and the world are identical, except for the
  network path in `customData`.
- The config differs only by the explicit graded defaults above.

No contract changes.
