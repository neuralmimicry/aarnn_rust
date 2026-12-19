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
now simulates every source pair. Cells that are not neurons or body-wall
muscles are held as passive cells (next section):

| Category | Pairs | Contacts | In the network |
|---|---|---|---|
| neuron–neuron | 1,080 | 4,315 | `w_gap` (unchanged) |
| neuron–body-wall muscle | 3 | 5 | `w_gap_out[0]` (outputs × hidden cells) |
| body-wall muscle–body-wall muscle | 96 | 1,427 | `w_gap_out[1]` (outputs × outputs) |
| neuron–hypodermis | 55 | 312 | `w_gap` (passive cell) |
| neuron–pharyngeal muscle | 23 | 36 | `w_gap` (passive cells) |
| pharyngeal muscle and marginal cell (among themselves) | 54 | 110 | `w_gap` (passive cells) |
| neuron (VC3)–vulval muscle | 4 | 8 | `w_gap_out[0]`, summed into VC3–MVULVA |
| uterine–uterine muscle | 10 | 40 | `w_gap` (passive cells) |
| uterine–vulval muscle | 4 | 16 | `w_gap_out[0]`, summed into each uterine cell–MVULVA |
| vulval–vulval muscle | 10 | 40 | merged: both cells are MVULVA, no current |
| anal/sphincter muscle and intestine | 6 | 24 | `w_gap` (passive cells) |

`connectome_labels.electrical_synapses.ledger` holds this table, by cell
family and matrix. The builder fails unless the ledger accounts for every
source pair (1,345), and fails if a junction reaches a cell the network
does not hold. Only the 10 vulval–vulval pairs carry no current: the
eight vulval muscles are one output (`MVULVA`, the 96-output contract).
Separating them would change the body contracts.

## Passive cells (keep-all-synapses rule, 18 Dec 2026)

Every non-neuronal cell that a synapse joins to the network is held as a
passive cell. The passive cells follow the 302 neurons in the hidden layer,
so neuron indices do not change. Each is a graded, non-spiking leaky
membrane that releases no transmitter (`Passive:<family>` types:
`graded_enabled`, `graded_release_max_hz` 0).

| Family | Cells | Cells |
|---|---|---|
| pharyngeal muscle | 22 | pm1–pm8 |
| pharyngeal marginal cell | 9 | mc1–mc3 |
| uterine muscle | 8 | um1a/um1p/um2a/um2p, L and R |
| stomatointestinal muscle | 2 | intL, intR |
| intestine | 1 | intestine (chemical synapses only) |
| anal depressor muscle | 1 | anal |
| anal sphincter muscle | 1 | sph |
| hypodermis | 1 | hyp |
| **Total** | **45** | (44 with the Busbice chemical source, which has no `intestine` target) |

`intL`/`intR` are the left and right stomatointestinal muscles: a pair of
muscles that wrap the posterior intestine and are gap-coupled to the anal
depressor and sphincter (WormAtlas, Muscle System - Nonstriated). Until 18
Dec they shared Cook's `intestine` family.

### Membrane parameters from cell size

Each passive type's capacitance and input resistance scale with its
membrane area against a neuron's. The cells are assumed to have a
neuron's specific membrane resistance and capacitance, so:

- C = C_neuron × A / A_neuron;
- R = R_neuron × A_neuron / A;
- the time constant R × C is the neuron's.

In the kernel's current unit a spiking neuron has C = 1 (the current is
dV/dt) and a graded cell has C = tau / R. The 302 neurons of the default
builds spike, so a passive cell gets tau = 0.85 ms, AVA's membrane time
constant, and R = tau / (A / A_neuron). (The optional graded-neuron
builds give their graded neurons C = 30 / 5 = 6; that predates this
change and is not resolved here.)

The earlier placeholder (input resistance 5 and tau 50 ms for every type,
copied from BANC glia) had no worm source. It remains available as
`--passive-membrane uniform`. Gap-junction conductances are unchanged.

**Sources.**

- **Reference neuron:** 0.65 pF, the mean whole-cell capacitance of AVA
  (0.77 pF) and AVE (0.53 pF), and tau 0.85 ms, AVA's predicted membrane
  time constant (Lindsay et al. 2011, *Nat. Commun.*,
  doi:10.1038/ncomms1304). C. elegans neuron capacitance follows membrane
  area at about 1 µF/cm² (Goodman et al. 1998, *Neuron*,
  doi:10.1016/s0896-6273(00)81014-4), so 0.65 pF is 65 µm².
- **Body:** about 1 mm long (Corsi, Wightman & Chalfie 2015, *Genetics*,
  doi:10.1534/genetics.115.176099). Mid-body width is 0.083 of the length,
  from N2 at 48 h: 60.3 µm wide at 725 µm long (Moore, Jordan & Baugh 2013,
  *PLoS One*, Table 1, doi:10.1371/journal.pone.0057142). That gives 83 µm.
- **Hypodermis:** hyp7 holds 139 nuclei and envelops the whole body except
  the extreme head and tail (WormAtlas, Hypodermis).
- **Pharynx:** about 100 µm long and about 20 µm wide at the posterior
  bulb, with 20 muscle cells in eight segments and 9 marginal cells
  (WormAtlas, Alimentary System - Pharynx).
- **Uterine muscles:** eight cells in four bands round the uterus lobes,
  two cells per band (WormAtlas, Egg-laying Apparatus).
- **Enteric muscles:** the stomatointestinal pair wraps the posterior
  intestine; the anal depressor is H-shaped, from the dorsal rectum wall
  to the dorsal hypodermis; the sphincter circles the intestine-rectum
  junction (WormAtlas, Muscle System - Nonstriated).
- **Intestine:** a tube of 20 epithelial cells (WormAtlas, Intestine).

WormAtlas pages were read through the Internet Archive, because the site's
certificate chain does not verify.

**Assumptions.** No measurement was found for the following. They are
recorded in `connectome_labels.passive_cells.geometric_assumptions`.

- the mean pharynx diameter, 0.65 of its maximum;
- the tail hypodermis, 50 µm;
- the uterus, 0.6 of the body width;
- the uterine bands, 10 µm wide;
- the posterior intestine, 0.35 of the body width, and the intestine,
  0.4;
- the stomatointestinal sheets, 20 µm long;
- the anal depressor, two 15 × 10 µm sheets;
- the sphincter, a 5 µm band round a 10 µm junction.

Sheets and plates count both faces.

| Family | Geometry | Area (µm²) | C (× neuron) | R (tau 0.85 ms) |
|---|---|---|---|---|
| hypodermis | sheet over the body between the pharynx and the tail hypodermis, apical + basal | 444,200 | 6,834 | 1.24 × 10⁻⁴ |
| pharyngeal muscle | one third of a pharynx segment (a wedge) | 421 | 6.5 | 0.131 |
| pharyngeal marginal cell | plate along one third of the pharynx, pharynx-radius deep | 433 | 6.7 | 0.128 |
| uterine muscle | half a band round a uterus lobe | 1,568 | 24 | 0.035 |
| stomatointestinal muscle | half the posterior intestine circumference × 20 µm | 1,829 | 28 | 0.030 |
| anal depressor muscle | two sheets | 600 | 9.2 | 0.092 |
| anal sphincter muscle | ring | 314 | 4.8 | 0.176 |
| intestine | tube without microvilli (a lower bound) | 177,700 | 2,734 | 3.1 × 10⁻⁴ |

The result for the hypodermis does not depend on the assumptions: as a
sheet covering most of the body, it has thousands of times a neuron's
membrane.

- **What this means.** The hypodermis behaves as a current sink held near
  rest, not as a shared node that synchronises its 55 neuron partners.
- **What it changes.** The intestine has no electrical synapse, so its
  value affects only its own voltage.
- **Solver.** Until 18 Dec the runtime's implicit gap solver treated
  every cell as unit capacitance, so it solved the hypodermis as a node
  that follows its partners. The solve is now capacitance-aware
  (`implicit_gap_currents_c`: (C + dt L) v_c = C v), so the sink acts on
  its partners.

The launcher's C. elegans checks now count neurons (302) separately from
passive cells. The sensory (48 and 24) and output (96) contracts are
unchanged.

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
| neuron → pharyngeal muscle | 68 pairs | 584 | `w_hh_rec` (passive cells) |
| neuron → hypodermis | 25 pairs | 347 | `w_hh_rec` (passive cell) |
| neuron → pharyngeal marginal cell | 5 pairs | 41 | `w_hh_rec` (passive cells) |
| neuron → intestine | 5 pairs | 15 | `w_hh_rec` (passive cells) |

Every Cook chemical synapse now reaches a held cell. GABAergic synapses
onto passive cells are negative, by the neuromuscular rule: AVL→intestine
1, DVB→hyp 12, DVB→intL 3, DVB→intestine 9 and VD13→intestine 1. In vivo,
AVL and DVB excite the enteric muscles through the EXP-1 cation channel
(Beg & Jorgensen 2003). That receptor-level exception is ledgered but not
modelled.

Compared with the Busbice pairs (`busbice_2014_comparison`, directed pairs
including neuromuscular junctions):

- Busbice has 3,689 pairs and Cook 4,669 (4,566 onto neurons and muscles,
  103 onto passive cells); 2,442 are shared.
- 2,227 pairs are in Cook only.
- 1,247 pairs are in Busbice only:
  - 593 directed pairs (380 cell pairs) are Cook gap junctions. In this
    build they exist once, as gap junctions only. In the Busbice build they
    were chemical synapses and gap junctions at the same time.
  - The other 654 are not in Cook at all.

The unit per synapse is 1/71: one over the largest count onto a neuron or
muscle (PHBL → PVCL). Busbice's is 1/37. Cook counts synapses in serial
sections, so its weights run about twice Busbice's.

**Weight rule for passive cells (coordinator decision, 18 Dec 2026).** A
passive cell must not rescale the neural wiring. The unit is therefore set
by the synapses onto neurons and muscles only. Their |w| stays ≤ 1, so
STDP bounds would never clip them, and the neural matrices are
bit-identical to the Cook build before passive cells (`12fe68cc…`).

Synapses onto passive cells use the same unit and may exceed 1. Two do,
both listed in `connectome_labels.weights.weights_over_1`:

| Synapse | Count | Weight |
|---|---|---|
| SABD → hyp | 142 | 2.0 |
| M4 → pm5vr | 72 | 1.014 |

Nothing clamps a non-plastic weight in this network:
- STDP and the bouton overlay run only when eta ≠ 0, and plasticity is off;
- the Dale and synaptic-scaling pass returns when strictness and strength
  are 0;
- the growth paths that clamp are off;
- the import and the morphology reconstruction leave magnitudes alone.

The ±250 current clamp bounds currents, not weights. If plasticity is ever
enabled on these cells, their weights would be clipped to `w_max`.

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
- **Muscles the bodies lack.** The 22 pharyngeal muscles, the 8 uterine
  muscles, and the anal and sphincter muscles are held as passive cells
  (above). Their synapses and junctions are simulated, but they drive no
  body part. The separate vulval muscle cells (`vm1`/`vm2`) are merged into
  the single `MVULVA` output inherited from Busbice. Making any of these
  muscles an output unit needs new body outputs, which changes the Webots
  24/96 and MuJoCo 48/96 contracts.

## Regenerated network files (18 Dec 2026)

Both files were built from Cook with the default options, from the
repository root. They are gitignored, so the hashes below identify them.

| File | Build | Contract | Size (bytes) | sha256 |
|---|---|---|---|---|
| `network_celegans.json` | defaults | MuJoCo 48/96 | 6,402,984 | `c38aca3417cd97debe992636729b2e5d2fee6fa0672b196674964158f35d0896` |
| `network_celegans_webots.json` | `--no-proprioception` | Webots 24/96 | 6,228,637 | `ceb50981f2f63f7b99a43c173c08e088dbdeefe24ae2520e840a080aac2e9661` |

These carry the area-derived passive membranes. The earlier build with
the uniform placeholder (`c49dada0…`, 6,394,499 bytes; Webots
`7919dcc3…`) has the same weights; it differs only in the passive types'
parameters and in the split of the enteric families.

Both hold 347 hidden cells: 302 neurons and 45 passive cells. They carry
4,669 chemical edges (273 inhibitory, 103 of the edges onto passive cells)
and 1,228 `w_gap` pairs (1,080 between neurons). `w_gap_out` holds the
96×347 cell–muscle and 96×96 muscle–muscle coupling. The neural block (302
neurons, 96 muscles) of `w_hh_rec`, `w_out`, `w_in` and `w_gap` is
bit-identical to the first Cook build (`12fe68cc…`, 5,087,499 bytes, 302
hidden cells), which the smoke test below also ran.

Checked against the deployed files (`ddf2becb…` and `12731f1b…`):

- **Unchanged:** `sensory_nodes` (48 and 24 names), `output_nodes` (96, same
  order), the 302 neurons (`neuron_nodes`, same order), and the neuron rows of
  `w_in`, `p_in` and `w_gap`. Passive-cell rows of `w_in` are zero.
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

**After #183 (19 Dec 2026).** The builder also writes
`connectome_labels.provenance` (`kind: "connectome"`), so a build from
main has new hashes. That label is the only difference from the files
above:

| File | Size (bytes) | sha256 |
|---|---|---|
| `network_celegans.json` | 6,403,139 | `5ff0ee6977a11445f443d372deccbc7b76c3ea286004488cae755c9258569135` |
| `network_celegans_webots.json` | 6,228,792 | `7b6e8823966a103a6f483fd3853f3d9c335f39b8bf2140984491a29b274fa7bf` |

## MuJoCo smoke test (18 Dec 2026)

`scripts/qa/probe_celegans_mujoco_behaviour.py`: 15,000 lockstep steps
(30 s), one run per network, memory-capped, no tuning. The silent control
moved 0.0068 body lengths in every run.

| Network | Passive cells | Claims passed | Net body lengths | Speed (mm/s) | Head cells |
|---|---|---|---|---|---|
| Cook `12fe68cc…` | none | 4/4 | 1.42 | 16.2 | 100 |
| Busbice with muscle gaps `c00f17a8…` | none | 4/4 | 0.92 | 10.4 | 63 |
| Deployed `ddf2becb…` | none | 4/4 | 0.39 | 4.4 | 28 |
| Cook `c49dada0…` | 45 | 3/4: move fails | 0.236 (threshold 0.25) | 2.7 | 42 |

All four networks wriggle on 23/23 joints and drive 96/96 outputs. None
shows a travelling wave: the median lag between neighbouring joints is
0 s, so the motion is not biological undulation.

These single runs used the snapshot's RNG seed. The replicates below
show that a fixed seed reproduces a run exactly, and that the seed alone
changes the distance travelled by up to 67 times (0.010 to 0.655 body
lengths in one arm). One run per network
therefore says little about the network.

## Seeded replicates (19 Dec 2026)

`NM_RUNNER_STEP_SEED` (probe `--seed`) reseeds the stepping thread's RNG
after import: spontaneous kicks and stochastic release. Each network ran
with seeds 1, 2 and 3: 15,000 lockstep steps, memory-capped, one run at a
time, no tuning. Arms:

- **pre:** Cook `12fe68cc…`, no passive cells.
- **uniform:** `c49dada0…`, 45 passive cells with the placeholder membrane
  (R 5, tau 50 ms).
- **derived:** `c38aca34…`, area-derived membranes, on the old unit-
  capacitance gap solve.
- **caware:** the same file on the capacitance-aware gap solve.

Mean ± sd over the three seeds:

| Arm | Net body lengths | Speed (mm/s) | Head cells | Frequency (Hz) | Output spikes | Move check |
|---|---|---|---|---|---|---|
| pre | 0.287 ± 0.122 | 3.26 ± 1.38 | 41.0 ± 16.5 | 0.50 ± 0.25 | 185,674 ± 1,588 | 2/3 |
| uniform | 0.235 ± 0.266 | 2.67 ± 3.02 | 38.7 ± 1.2 | 0.59 ± 0.12 | 182,616 ± 1,225 | 1/3 |
| derived | 0.209 ± 0.203 | 2.37 ± 2.30 | 36.7 ± 5.5 | 0.22 ± 0.21 | 181,734 ± 939 | 1/3 |
| caware | 0.246 ± 0.356 | 2.79 ± 4.04 | 33.3 ± 13.6 | 0.33 ± 0.13 | 179,368 ± 1,303 | 1/3 |

- **Neighbour lag:** the median lag between neighbouring joints is 0 s in
  all 12 runs, with no same-sign lag fraction. No arm shows a travelling
  wave.
- **Every failed check is `move`.** Sense, wriggle and explore pass in
  every run.
- **Reproducible:** a repeat of uniform seed 1 is identical in every
  metric. Pre seed 1 on the capacitance-aware build is identical to pre
  seed 1 on the old build, as expected: that network has no graded cell.

Paired differences from pre, by seed (1, 2, 3):

| Arm − pre | Net body lengths | Output spikes |
|---|---|---|
| uniform | −0.193, +0.118, −0.082 | −2,648, −1,536, −4,990 |
| derived | −0.092, +0.009, −0.152 | −4,486, −1,429, −5,904 |
| caware | −0.242, +0.233, −0.115 | −7,901, −2,973, −8,044 |

**Does post-B5 differ from pre-B5?** Not in movement, at this sample size.

- **Movement:** the paired differences in distance change sign. Seed 2 is
  each arm's best run, and the seed effect is larger than the arm effect.
  With three pairs, even a consistent sign gives at best p = 0.25 (exact
  sign-flip, two-sided), so movement differences need far more seeds.
  About 30 seeds are needed for a 0.08 body-length effect at the observed
  0.15 sd.
- **Output spikes:** these do differ consistently. Passive cells lower the
  output spike count in all nine pairs: 1.7 % (uniform), 2.1 % (derived)
  and 3.4 % (capacitance-aware). The order follows how strongly the
  passive cells act as sinks.

The earlier single run of `12fe68cc…` at 1.42 body lengths used another
seed and an older runtime. It lies outside this seeded range.
