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
- `ommatidia_types.csv`: the 721 ommatidia of one eye (NeuroMechFly v2 `ommatidia_id_map.npy` id − 1), pale or yellow (216 pale, 505 yellow), and each one's pixel count and centroid in the 512 × 450 NeuroMechFly eye image. The same lattice serves both eyes.

**Naming rule.** `dros_s_<organ>_<site>_<class>[_<tuning>][_<k>]`, lower case, `[a-z0-9_]` only.
- `<organ>`: `feco` (femoral chordotonal organ), `co` (other chordotonal organs), `hp` (hair plate), `cs` (campaniform sensilla), `brs` (mechanosensory bristles), `tbt` (taste-bristle tactile neuron), `tpt` (taste-peg tactile neuron), `phm` (pharyngeal mechanosensory), `grn` (gustatory receptor neuron), `hal` (haltere), `wingb` (wing base), `teg` (tegula), `abdpp` (abdominal proprioceptor), `jo` (Johnston's organ), `orn` (olfactory receptor neuron), `hrn` (hygrosensory receptor neuron), `eye` (photoreceptor).
- `<site>`: a leg is `lf lm lh rf rm rh` (left/right × front/middle/hind, as the motor names) followed, where needed, by the part (`cx`, `tr`, `fe`, `ti`, `ta`, `ta1`, `ta25` = fused tarsomeres 2–5, `tita`); a paired organ is `l` or `r` joined to the organ site (`lant`, `rpalp`, `llab`, `rphx`, `lprost`, `rneck`, `lhead`, `lthx`, `rabd`); halteres, wing hinges and eyes use `l`/`r` alone; a midline site has no side (`haus`, `term`).
- `<class>` and `<tuning>`: the neuron class (`claw`, `hook`, `club`, `sugar_gr5a`, `or42b`, `r7`, …) and the stimulus direction it prefers (`flex`, `ext`, `pro`, `rem`, `ipsi`, `contra`, `up`, `dn`).
- `<k>`: the member of a range-fractionated group (0 = lowest threshold).
- No label starts `dros_s_<two digits>_`, so the legacy fly's device regex never matches one.
