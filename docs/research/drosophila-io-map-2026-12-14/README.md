# Drosophila BANC robot I/O map (14 December 2026)

Tables behind `docs/research/drosophila-io-map-2026-12-14.md`:

- `outputs_48.csv`: identity of the 48 brain outputs of `network_drosophila_banc.json` in BANC v888.
- `mn_joint_map.csv`: the 21 motor neurons, their muscles, the robot joint they move and the command direction.
- `joint_coverage.csv`: MNs per robot joint, and the outputs the current hash mapping uses.
- `dn_routing.csv`: where each of the 27 descending neurons sends its output (direct and two-hop onto the MNs).
- `sensors_418.csv`: the 418 sensory channels and the neurons they feed today.

Source: BANC v888 (Bates et al. 2026, Nature 656:957-970, doi:10.1038/s41586-026-10735-w;
data doi:10.7910/DVN/7WTH1N), CC BY 4.0. Derived tables, research use.

## Sensory channels (milestone M3)

- `sensory_channels.csv`: the senses of the DrosophilaMelanogaster body (sensory contract `drosophila_senses_v1`), one row per channel group. It is the authoritative label table: the controller (simulation_environment `fly_senses.hpp`) and the network import (M4) both follow it. Columns:
  - `group`, `label_pattern`, `n_channels`: the channel labels. `{a..b}` expands to the integers a to b inclusive, zero-padded to the width written (`{000..720}` gives `000` … `720`); a pattern without braces is one channel.
  - `sex`: `both`, or `male` for channels only the male body (D30) has.
  - `organ`, `device_source`, `site`, `side`, `segment`, `modality`, `response`: the sense organ, what in the simulated body drives it and how the model afferent responds.
  - `banc_field`, `banc_value`, `banc_filter`: how to select BANC v888 neurons for the channel (annotation column and value, then side and other filters). `+` joins two columns that must both match; `|` separates alternative values.
  - `banc_count_both`, `banc_count_side`, `banc_count_note`: neurons available (v888 both sides; the side count is v888 where the taste record gives it, else the local BANC v626 table).
  - `malecns_class`, `malecns_types`, `malecns_filter`, `malecns_count_side`: the same for the male CNS v1.0 (its `class/subclass` tags, cell types, entry nerve; counts from the v1.0 segment properties). BANC sensory cell types use the MANC names, so `malecns_types` lists the types found under the BANC class in the v626 table (for example claw = SNpp50/SNpp51).
  - `confidence`, `source`.
  - Selector rules (as the M4 import reads them): text in parentheses is a note and is ignored; a `banc_field` or `malecns_types` that starts with `(` means the connectome has no neurons for the channel, and the note says why (`absent in BANC v888: …`). `malecns_filter` keys are male CNS columns (`entryNerve`, `receptorType`, …); the row's `side` is added to the male selector. `*` in a male type is a wildcard.
  - Shared pools: groups whose selectors are identical draw on one pool of neurons, which the import deals to their channels round-robin by body id (M4 decision D39), so no neuron feeds two groups. If a pool has fewer neurons than channels, channels share a neuron, each with a share of its synapses. With the 15 December selectors, 226 BANC groups share 89 pools (173 pools in all) and 230 male CNS groups share 85 (162 in all). The table does not split a pool by stimulus where the connectome does not (for example the five campaniform fields of a leg, or the three hair plates of a coxa and trochanter).
  - Connectome data or assignment: a selector by an annotated sense-organ class (BANC `cell_sub_class`, or the male CNS type of that organ) is connectome data. Rows that rest on a cross-reference or a cell type instead of an organ annotation say so in `confidence` or `banc_count_note`: the male abdominal and terminalia bristles and the male front-leg campaniform neurons (types from BANC's MANC cross-references), and BANC's front-leg orphans of the chordotonal types SNpp43/SNpp44 in the TiTa rows.
  - Absent in a connectome (the channel exists in the body but has no afferents there): the middle-leg taste-bristle tactile neurons (`tbt_lm_ta`, `tbt_rm_ta`) in both; in the male CNS also the front-leg TiTa chordotonal organ (`co_lf_tita_*`, `co_rf_tita_*`), the right JO-D (`jo_rant_d`) and Ir52c/d (`grn_*_ta1_ir52cd`).
- Frames: the controller sends one value per channel per frame, 1 if the afferent fired since the previous frame, so a frame carries at most one spike per channel. The spike trains run on simulated time. In the senses probe a frame is 32 ms of simulated time and runs repeat exactly; in the fleet a frame follows the controller's wall-clock inference interval, so its contents do not repeat from run to run (ExecPlan D56).
- `ommatidia_types.csv`: the 721 ommatidia of one eye (NeuroMechFly v2 `ommatidia_id_map.npy` id − 1), pale or yellow (216 pale, 505 yellow), and each one's pixel count and centroid in the 512 × 450 NeuroMechFly eye image. The same lattice serves both eyes.

**Naming rule.** `dros_s_<organ>_<site>_<class>[_<tuning>][_<k>]`, lower case, `[a-z0-9_]` only.
- `<organ>`: `feco` (femoral chordotonal organ), `co` (other chordotonal organs), `hp` (hair plate), `cs` (campaniform sensilla), `brs` (mechanosensory bristles), `tbt` (taste-bristle tactile neuron), `tpt` (taste-peg tactile neuron), `phm` (pharyngeal mechanosensory), `grn` (gustatory receptor neuron), `hal` (haltere), `wingb` (wing base), `teg` (tegula), `abdpp` (abdominal proprioceptor), `jo` (Johnston's organ), `orn` (olfactory receptor neuron), `hrn` (hygrosensory receptor neuron), `eye` (photoreceptor).
- `<site>`: a leg is `lf lm lh rf rm rh` (left/right × front/middle/hind, as the motor names) followed, where needed, by the part (`cx`, `tr`, `fe`, `ti`, `ta`, `ta1`, `ta25` = fused tarsomeres 2–5, `tita`); a paired organ is `l` or `r` joined to the organ site (`lant`, `rpalp`, `llab`, `rphx`, `lprost`, `rneck`, `lhead`, `lthx`, `rabd`); halteres, wing hinges and eyes use `l`/`r` alone; a midline site has no side (`haus`, `term`).
- `<class>` and `<tuning>`: the neuron class (`claw`, `hook`, `club`, `sugar_gr5a`, `or42b`, `r7`, …) and the stimulus direction it prefers (`flex`, `ext`, `pro`, `rem`, `ipsi`, `contra`, `up`, `dn`).
- `<k>`: the member of a range-fractionated group (0 = lowest threshold).
- Photoreceptors are the exception to this order: `dros_s_eye_<side>_<ommatidium>_<class>` (for example `dros_s_eye_l_119_r16`), with the ommatidium id (`000`–`720`, `ommatidia_types.csv`) before the class (`r16`, `r7`, `r8`).
- No label starts `dros_s_<two digits>_`, so the legacy fly's device regex never matches one.

## Orphan leg afferents bound by connectivity (23 December 2026, r16)

BANC v888 leaves 110 leg-nerve SNta afferents on type channels (`dros_s_type_<type>_<side>`) that the body never drives, because their `cell_sub_class` is a leg orphan class or empty. Among them are the inputs of IN06B070 (SNta37, SNta29, SNta20) and of Moonlander, AN06B002 (SNta21). `scripts/bind_orphan_afferents.py` binds them to a contract pool by data, and the import takes the table with `aarnn-connectome-import bio --afferent-bindings` (the male CNS needs no table: its SNta are all selected by entry nerve).

- Leg and side come from the annotated nerve of entry, and modality from `cell_function`. A tactile cell goes to its leg's bristle pool. A cell annotated proprioception, which conflicts with its SNta name, could only go to that leg's proprioceptive pools, and only if the connectivity said which.
- Validation: each cell's output vector (synapse counts onto its postsynaptic partners, L2-normalised) is compared by cosine with each pool's centroid. Leave-one-out over the 4,733 already-bound leg-nerve afferents gives these accuracies: pool 0.867, leg and side 0.977, modality 0.937. Per leg, leg-and-side accuracy is 0.968 to 0.987.
- Confidence floor, set per kind of pick: the lowest cosine bin (0.05 wide, at least 20 LOO picks) from which every populated bin's picks are right in at least 95 % of cases.
  - Bristle-pool picks: the floor is 0.15, with precision 0.95 to 0.99 in every bin from there up and recall 0.94.
  - Proprioceptive-pool picks: they never reach 95 % (at most about 0.87), so no proprioception-annotated orphan is bound.
- An orphan is bound only if the centroid pick is its annotated pool (same leg, side and modality) at or above the floor. Results:
  - 63 of 110 are bound, all to bristle pools: lh 29, lm 11, rm 10, rh 8, rf 5, lf 0. The bound cosines run from 0.197 to 0.711.
  - Of the four named types (SNta20, SNta21, SNta29, SNta37), 32 of 70 are bound.
  - 27 are unbound because the pick is a different modality or leg. 20 are unbound because they fall below the floor, which covers every proprioception-annotated cell.
- No data basis for the segment: inside a leg's bristle pool, LOO picks the right segment (cx, fe, ti or ta) in only 0.15 to 0.31 of cases, below the majority-class chance of about 0.40. The import therefore appends the bound cells to the pool after its own members, and they are dealt round-robin to its channels like the rest. The `group` column of the table names the pool by its first group (`brs_<leg>_cx`). It does not name a segment.
- Not bound and out of scope (not on a leg nerve): 290 wing-margin and 34 haltere bristle neurons.
- Files:
  - `afferent_bindings_banc.csv`: the import table (`cell_id`, `group`, `cosine`).
  - `afferent_bindings_banc_review.csv`: every candidate with its pick, cosines and decision.
  - `afferent_bindings_banc_report.json`: the LOO curves and counts.
