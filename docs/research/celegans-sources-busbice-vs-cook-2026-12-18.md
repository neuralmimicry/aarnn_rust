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
