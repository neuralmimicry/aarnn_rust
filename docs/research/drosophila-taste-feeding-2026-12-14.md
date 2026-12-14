# Drosophila taste, feeding and food smell: evidence record for the biomimetic fly

Date: 14 Dec 2026. Read-only study. The tables are in this directory.

**Purpose.** This note supports the body, sensor and network design in the ExecPlan `docs/execplans/biomimetic-drosophila.md`. The aim is a fly that tastes through its feet, eats with its proboscis and finds food by smell, as in biology. Every taste organ and smell organ maps to real sensory neuron classes. Every proboscis movement maps to real motor neurons (MNs).

**Data.**
- BANC v888 (Harvard Dataverse, publication version V3, doi:10.7910/DVN/7WTH1N; CC BY 4.0, research use). Files read on the archive host: `banc_888_meta.feather` (188,508 rows), `codex_annotations.parquet` and `banc_888_edgelist_simple_v3.feather` (read by column selection).
- Cite: Bates AS, Phelps JS, Kim M, Yang HH, ... Wilson RI, Lee W-CA (2026). *Distributed control circuits across a brain-and-cord connectome.* Nature 656:957-970. doi:10.1038/s41586-026-10735-w.
- The BANC fly is an adult **female**.
- Literature: primary papers, with a DOI for every number. A number that could not be checked is marked "unverified".

**Files.**

| file | content |
|---|---|
| `gustatory_sensilla.csv` | sensilla and GRNs per body site, with literature and BANC counts |
| `grn_classes.csv` | 13 GRN classes: receptors, ligands, dose-response, projection, behaviour, state modulation, BANC label |
| `proboscis_mn.csv` | proboscis and pharynx MNs: muscle, movement, BANC type and nerve, BANC inputs |
| `olfactory_food.csv` | food, fermentation and CO2 smell channels, plus hygro- and thermosensors, with BANC counts |
| `banc_sensory_counts.csv` | BANC counts, each with the exact annotation column and value |
| `feeding_circuit_neurons.csv` | the PER pathway by literature name, with BANC type, transmitter, side counts and `root_888` IDs |
| `banc_supplement/` | raw BANC connectivity: `grn_outputs.csv`, `grn_to_mn_2hop.csv`, `grn_to_per_and_walk_dn.csv`, `leg_taste_an_outputs.csv`, `mn_inputs.csv` |

## Headline counts

**Literature (per side, female unless stated):**
- **Labellum (one half):**
  - 31 taste bristles: 9 L-type, 11 I-type and 11 S-type (Weiss et al. 2011, doi:10.1016/j.neuron.2011.01.001).
  - Each L and S bristle has 4 GRNs; each I bristle has 2. That gives 102 bristle GRNs (my arithmetic). EM counts are 105-108 in females and 90 in males (Tastekin et al. 2026, doi:10.1016/j.cell.2026.08.016; read from a preprint figure).
  - About 30 taste pegs, each with 1 GRN and 1 mechanosensory neuron (Vosshall & Stocker 2007, doi:10.1146/annurev.neuro.30.051606.094306).
- **Tarsi:**
  - Fore, mid and hind tarsi carry about 28, 21 and 22 taste sensilla (Ling et al. 2014, doi:10.1523/JNEUROSCI.0649-14.2014).
  - Each tibia has 10-12 more "presumptive" taste sensilla (Ling 2014).
  - The male foreleg has more: tarsomere 1 has about 11 against the female's 7 (Hopkins et al. 2023, doi:10.1371/journal.pbio.3002148). Older counts give about 50 per male foreleg against 37 per female foreleg (Vosshall & Stocker 2007).
- **Pharynx:** 24 GRNs per side: LSO 10, VCSO 8, DCSO 6 (Chen & Dahanukar 2017, doi:10.1016/j.celrep.2017.11.041).
- **Wing margin:** about 40 taste bristles per wing, each with 4 GRNs (Vosshall & Stocker 2007). The EM count is 192-196 GRNs per side (Tastekin 2026).
- **Ovipositor:** about 10 poorly characterised sensilla (Vosshall & Stocker 2007). No taste receptor data were found (unverified).

**BANC v888 (both sides, annotated cells):**

| class | annotation used | count (L/R) |
|---|---|---|
| all gustatory sensory neurons | `super_class` sensory* and (`cell_function` gustatory or a taste `cell_class`) | 1,525 (incl. 80 sensory_ascending) |
| labellar taste-bristle GRNs | `cell_sub_class` = labellum_taste_bristle_gustatory_neuron | 232 (111/121) |
| labellar taste-peg GRNs | labellum_taste_peg_gustatory_neuron | 61 (31/30) |
| pharyngeal GRNs | pharynx_internal_taste_sensillum_gustatory_neuron | 47 (21/26) |
| anterior digestive tract GRNs (types ENS1-3) | anterior_digestive_tract_internal_taste_sensillum_gustatory_neuron | 40 (20/20) |
| leg GRNs, front / mid / hind | {front,middle,hind}_leg_taste_bristle_gustatory_neuron | 288 / 220 / 261 |
| wing-margin GRNs | wing_margin_taste_bristle_gustatory_neuron | 304 (117/187) |
| taste-sensillum mechanosensory | taste_peg_tactile 77; taste_bristle_tactile 114; pharynx tactile 51 | 242 |
| olfactory receptor neurons | `cell_class` = olfactory_receptor_neuron (antenna 2,812, palp 195) | 3,007 |
| hygrosensory / thermosensory | `cell_class` hygro- / thermosensory_receptor_neuron | 90 / 31 |
| proboscis, pharynx, salivary and crop MNs | `super_class` motor and `body_part_effector` in {proboscis, pharynx, salivary_gland, crop} | 66 (35 proboscis, 22 pharynx, 2 salivary, 7 crop) |

**Are the labellar GRNs in BANC? Yes.** The labellar, pharyngeal and leg GRNs are all reconstructed and typed:
- Labellar GRNs enter the SEZ through the maxillary-labial nerve, which is inside the volume. BANC counts 232 bristle GRNs, about 10% more than 2 × 102.
- Pharyngeal GRNs enter through the pharyngeal and accessory pharyngeal nerves.
- Organs outside the CNS are *not* in BANC: the corpora cardiaca (AKH cells), the gut and crop sensory endings, and the muscles. Only the neurons' central arbours are.


## 1. Taste organs (see `gustatory_sensilla.csv`)

| site | sensilla per side | GRNs per sensillum | GRN classes | BANC GRNs (L/R) |
|---|---|---|---|---|
| labellum L (L1-L9) | 9 | 4 + 1 mechanosensory | sugar Gr64f, water ppk28, high-salt Ppk23-glut (IR7c), Ir94e; no bitter | 111/121 for all labellar bristles |
| labellum I (I0-I10) | 11 | 2 + 1 | sugar Gr64f, bitter Gr66a | (as above) |
| labellum S (S0-S10) | 11 | 4 + 1 | water, sugar, bitter (S-a 6, S-b 3; S-c S4/S8 have no bitter response), Ppk23 | (as above) |
| labellar taste pegs | about 30 | 1 + 1 | carbonation, yeast/amino acid (Ir76b), fatty acid (IR56d) | 31/30 |
| pharynx LSO | 9 (6 mechanosensory only) | #7: 8; #8, #9: 1 each | sugar (Gr43a, Gr61a/64d/64e), water, bitter (L8, L9), Ir76b | LSO + VCSO 15/19 |
| pharynx VCSO | 3 (2 in older counts) | 8 GRNs in total | Gr43a, ppk28, Ir76b | (with LSO) |
| pharynx DCSO | 2 | 3 | no Gr-GAL4; Ir76b | 6/7 |
| foreleg tarsus (T1-T5) | 28 (7/4/4/5/8) | 2-4 + 1 | sugar, low salt, bitter, ppk23/ppk25/ppk29 pheromone, Ir52a/b, Ir76b | 155/133 |
| midleg tarsus | 21 (6/4/1/4/6) | 2-4 | as foreleg | 114/106 |
| hindleg tarsus | 22 (6/4/2/4/6) | 2-4 | as foreleg | 124/137 |
| tibia (each leg) | 10-12 presumptive | unverified | unverified | not separated from tarsi |
| anterior wing margin | about 40 per wing | 4 | sweet and bitter responses; IR52a; ppk23/25/29 | 117/187 |
| ovipositor (vaginal plates) | about 10 | "multiply innervated" (unverified) | unverified | none annotated |

Sources and caveats:
- The per-tarsomere splits were read from Ling et al. 2014 figures; the totals are in the text.
- The two S-a / I-a split counts are from the Weiss et al. 2011 sensillum maps.
- Jaeger et al. 2018 (doi:10.7554/eLife.37167) gives the L/I/S class composition.
- McDowell et al. 2022 (doi:10.1016/j.cub.2022.06.012) places IR7c in the glutamatergic high-salt (Ppk23-glut) GRNs.
- Cury & Axel 2023 (doi:10.1038/s41593-023-01332-5) find that the about 150 terminalia bristles are single-neuron mechanosensors. Ovipositor taste is therefore still unconfirmed.

**BANC modality labels (`cell_function_detailed`) by site, both sides:**
- **Labellar bristles:** sugar 78 (Gr64f 18; Gr64f + Ir56b "sugar, low_salt" 60), bitter Gr33a 48 plus "aversive" 17, heavy_metal Ir47a 39, amino_acids Ir94e 24, water ppk28 17, unlabelled 9.
- **Taste pegs:** fatty_acids Ir56d/Gr64e 52; sugar Gr5a/Ir60d 9.
- **Legs:**
  - sugar Gr5a 211, sugar/low salt 83, bitter Gr33a 74;
  - ppk23 or ppk23 + ppk25 302 (including the "contact_pheromone" variants);
  - Ir52a/b 96.
- **Wing:** sugar (Gr43a/Gr64f/Gr5a) 152, ppk23 86, ppk23 + ppk25 66.
- **Pharynx:** water 7, fatty acid 8, "ingested_material" (Ir10a, Ir100a, Ir60d, Ir67c, Gr77a) 12, unlabelled 20.

## 2. GRN classes (see `grn_classes.csv`)

Firm numbers that a sensor model can use:
- **Sugar:**
  - L-type labellar sensilla give the largest sugar responses (Hiroi et al. 2002, doi:10.2108/zsj.19.1009).
  - Trehalose responses are near saturation at 100 mM, slightly higher at 300-900 mM (Jiao et al. 2008, doi:10.1016/j.cub.2008.10.009).
  - Thresholds and EC50 in tip recordings: unverified (Dahanukar et al. 2007, doi:10.1016/j.neuron.2007.10.024, not read in full).
- **Behavioural sugar threshold depends on hunger.** For the same 50-60% PER, fed flies need 800 mM sucrose, flies wet-starved 1 day need 300 mM and flies starved 2 days need 200 mM (Inagaki et al. 2014, doi:10.1016/j.neuron.2014.09.032).
- **Bitter:**
  - 10 mM caffeine gives 60.8 ± 3.3 spikes/s in S5 (Weiss 2011).
  - Response threshold lies between 0.1 and 1 mM (as quoted; check the tastant in the source).
  - Berberine latency is 43 ± 2 ms in I-a against 81 ± 6 ms in S-a (Weiss 2011).
- **Water:**
  - 12.0 ± 0.9 spikes/s to water, 0.8 ± 0.1 in ppk28 mutants (Cameron et al. 2010, doi:10.1038/nature09011).
  - The response is inhibited by rising osmolarity. In cultured cells PPK28 responds at 216 and 174 mmol/kg; isotonic is 303 (Chen et al. 2010, doi:10.1523/JNEUROSCI.0627-10.2010).
- **Salt:**
  - Preference peaks at 50 mM NaCl; food at 200 mM or more is rejected (Zhang et al. 2013, doi:10.1126/science.1234133).
  - High-salt S6 responses are maximal at 500 mM (Zhang 2013).
  - Low salt is carried mainly by IR56b in sweet GRNs (Dweck et al. 2022, doi:10.1016/j.cub.2022.02.063).
  - High salt is carried by bitter GRNs, Ppk23-glut/IR7c GRNs (McDowell 2022) and a pharyngeal Ir60b pair (Sang et al. 2024, doi:10.7554/eLife.93464). ppk7 in high-salt neurons: unverified.
- **Fatty acid:**
  - Significant PER from 0.01% to 1% (Masek & Keene 2013, doi:10.1371/journal.pgen.1003710).
  - The response plateaus at about 1% and falls at higher concentration through bitter GRNs (Ahn et al. 2017, doi:10.7554/eLife.30115).
- **Acid:**
  - L6 HCl responses peak at about 1 mM (Mi et al. 2021, doi:10.1038/s41467-021-23490-5).
  - Flies mildly prefer 1% acetic acid and avoid 5% and 10% (Rimal et al. 2019, doi:10.1016/j.celrep.2019.01.042).
- **Adaptation time constants:** none verified for any class. A model must treat them as free parameters.

## 3. What BANC has, and what it lacks

**Present and usable:**
- Every taste organ that sends axons to the CNS: labellum, taste pegs, pharynx, anterior digestive tract, legs and wing.
- Taste-sensillum mechanosensory neurons.
- 3,007 ORNs typed by glomerulus, with a BANC food-valence label.
- Hygro- and thermosensory neurons typed by glomerulus.
- All proboscis MNs by McKellar name (MN1 to MN13, with BANC sub-types 2Da/2Db and 4a/4b).
- Crop-entry MNs (CEM).
- Internal-state cells:
  - ISNs (4, Ilp3);
  - insulin-producing cells (`m_NSC_DILP`, 16);
  - Dh44 neurosecretory cells (6);
  - OA-VPM4 (2);
  - one Gr43a "hemolymph_sugar" neuron (SLP444).

**Missing or unannotated:**
- **Body-site detail.**
  - Labellar GRNs carry no sensillum type (L/I/S) or sensillum number.
  - Leg GRNs carry no tarsomere or tibia assignment.
  - LSO and VCSO are pooled.
- **Asymmetries that suggest incomplete annotation:**
  - labellar water GRNs, 2 left against 15 right (the left ones may sit under "heavy_metal, Ir47a", 27 left against 12 right);
  - wing GRNs, 117 against 187;
  - front-leg taste-bristle tactile neurons, 36 against 4;
  - no midleg taste-bristle tactile neurons at all.
- **No label for** high salt, carbonation, acid or amino acid (except "amino_acids, Ir94e"). BANC uses Ir47a "heavy_metal", which I did not check in the literature.
- **No ovipositor GRNs.** Terminalia bristles (88) and reproductive-tract sensory neurons (34, including 6 SPSN) are present.
- **Female only.** Male-specific features are absent: the extra foreleg bristles and the male-specific Gr68a neurons (Bray & Amrein 2003, doi:10.1016/S0896-6273(03)00542-7).
- **Literature names not in BANC:** Bract, Scapula, Cleaver, IN1, PERin, TPN1-3 and TH-VUM. Mapped through FlyBase synonyms for the Shiu et al. 2024 supplement: Fdg, Rattle, Roundup, Rounddown, Roundtree, Usnea, Phantom, Zorro, Clavicle, Fudog, FMIn and G2N-1 (section 6.2).
- **Labels that disagree with the literature:**
  - TRN_VP2 is labelled "Gr28a"; the hot cells use Gr28b(D) (Ni et al. 2013, doi:10.1038/nature12390).
  - ORN_DC1 is labelled "aversive_volatile"; Or19a (DC1) drives egg-laying preference for citrus (Dweck et al. 2013, doi:10.1016/j.cub.2013.10.047).
- **Proofreading:**
  - 1,810 of 2,812 antennal ORNs are proofread.
  - The gustatory neurons are almost all proofread: 1,492 of 1,525.
- **MN annotation:**
  - MN12V (McKellar) has no BANC type.
  - 5 pharyngeal MN types (MNx01-05) have no muscle.
  - BANC transmitter predictions for these MNs (GABA or ACh) should be overridden. Fly MNs are taken as glutamatergic; this is unverified for the proboscis.

## 4. Proboscis and pharynx motor system (see `proboscis_mn.csv`)

The proboscis has three segments (rostrum, haustellum, labellum) moved by 16 muscles (McKellar et al. 2020, doi:10.7554/eLife.54978). McKellar et al. is an eLife paper titled "Controlling motor neurons of every muscle for fly proboscis reaching".

| movement | MN (BANC type, cells L/R) | muscle | evidence |
|---|---|---|---|
| rostrum protraction (lift) | MN9 (1/1) | 9, "protractor of rostrum" | necessary and sufficient (Gordon & Scott 2009, doi:10.1016/j.neuron.2008.12.033; McKellar 2020) |
| rostrum retraction | MN1 (2/2); accessory MN2V (1/1), MN2Da/Db (1/1 each) | 1; 2V; 2D | McKellar 2020 (for MN2, Schwarz et al. 2017 instead report haustellum extension, doi:10.7554/eLife.19892) |
| haustellum extension | MN4a (2/2), MN4b (1/1) | 4 | McKellar 2020 |
| haustellum flexion | MN3L (1/2), MN3M (1/1) | 3 | McKellar 2020 |
| labellar extension | MN6 (1/1) | 6 | both papers |
| labellar opening (abduction / spreading) | MN7 (2/2); MN8 (1/1) | 7; 8 | MN7 per McKellar; MN8 "potential" per Schwarz |
| cibarial pump and swallowing | MN11D, MN11V, MN12D (1/1, 1/1, 2/2); MN10 (1/2); MN5 (1/1) | 11, 12 (cibarial dilators); 10; 5 | MN11 + MN12 together give pumping; MN12 alone gives a sustained cibarium expansion (Manzo et al. 2012, doi:10.1073/pnas.1120305109; quoted from the first author's thesis) |
| salivation | MN13 (1/1) | 13 | predicted valve (McKellar 2020) |
| crop entry | CEM (4/3) | crop muscle | BANC label only |

- **Exit nerves.** BANC agrees with McKellar's dorsal/ventral split. MN1, 2, 4, 6, 7, 8 and 13 leave by the maxillary-labial nerve. MN3, 5 and 9 leave by the pharyngeal/accessory pharyngeal nerve, and MN10-12 by the pharyngeal nerve.
- **Extension order.** Rostrum lift, then haustellum extension, then labellar extension, then labellar spreading, then retraction. It is not a reflex chain: "the execution of one movement does not automatically trigger the initiation of the subsequent movement" (Schwarz 2017). Each step needs its own command.
- **Pump.** About 6 Hz. The rate barely changes with sucrose concentration or hunger but falls with viscosity, because most of the cycle is filling (Manzo thesis; the PNAS text was not read).
- **MN inputs in BANC.** 71-93% of each MN's input comes from central-brain (SEZ) interneurons.
  - MN9 (5,632 input synapses): 24% from descending neurons, 3% from sensory neurons.
  - The pump MNs MN11D (5,376) and MN12D (10,943): 92-93% from SEZ interneurons. The largest single sources are CB0910 → MN11D (1,359) and CB0774/CB0507 → MN12D (997/967).

## 5. Food smell, CO2, humidity and temperature (see `olfactory_food.csv`)

| channel | glomerulus | ligand | valence | BANC (L/R) |
|---|---|---|---|---|
| Or42b | DM1 | ethyl acetate | attraction; DM1 + VA2 are necessary and sufficient for vinegar attraction (Semmelhack & Wang 2009, doi:10.1038/nature07983) | 45/45 |
| Or92a | VA2 | 2,3-butanedione | attraction (same source) | 39/46 |
| Or59b | DM4 | methyl acetate (de Bruyne et al. 2001, doi:10.1016/S0896-6273(01)00289-6) | unverified | 35/26 |
| Or22a/b | DM2 | ethyl hexanoate, ethyl butyrate (Dobritsa et al. 2003, doi:10.1016/S0896-6273(03)00094-1) | unverified | 35/25 |
| Or19a | DC1 | valencene, limonene | egg-laying preference (Dweck 2013) | 25/27 |
| Or56a | DA2 | geosmin | aversion (Stensmyr et al. 2012, doi:10.1016/j.cell.2012.09.046) | 18/19 |
| Ir84a | VL2a | phenylacetic acid, phenylacetaldehyde | food odour that promotes male courtship (Grosjean et al. 2011, doi:10.1038/nature10428) | 56/48 |
| Ir64a | DC4, DP1m | acids | avoidance of acidic odours (Ai et al. 2010, doi:10.1038/nature09537) | 19/11, 8/5 |
| Ir75a | DP1l | acetic acid (Silbering et al. 2011, doi:10.1523/JNEUROSCI.2360-11.2011) | unverified | 24/26 |
| Ir92a | VM1 | ammonia, amines | attraction (Min et al. 2013, doi:10.1073/pnas.1215680110) | 19/20 |
| Gr21a + Gr63a | V | CO2 | innate avoidance (Suh et al. 2004, doi:10.1038/nature02980; Jones et al. 2007, doi:10.1038/nature05466) | 42/49 |
| Ir40a (dry) | VP4; BANC adds VP1d, VP1l | dry air | dry-seeking when hydrated (Knecht et al. 2017, doi:10.7554/eLife.26654) | 20/15; 10/9; 8/8 |
| Ir68a (moist) | VP5; BANC adds VP1m | humid air | moist-seeking when dehydrated (Knecht 2017) | 11/9; 8/8 |
| Ir21a (cold) | VP3 | cooling | Budelli et al. 2019, doi:10.1016/j.neuron.2018.12.022 | 3/3 |
| Gr28b(D) (hot) | VP2 | warming | Ni et al. 2013 | 3/3 |

BANC's own food labels group the ORNs as follows (cells, both sides):
- yeasty 562 (e.g. DM1, DM3, DM4, DM5, VA3, VA4, VA6);
- alcoholic fermentation 455 (e.g. DM2, VA2, DP1l, DP1m, VM3, VC4);
- decaying fruit 432 (e.g. VL1, VL2a, VM1, VM4);
- fruity 206;
- aversive 226;
- CO2 91.

Hunger modulation: starvation raises Or42b ORN presynaptic gain through sNPF/sNPFR1, and insulin suppresses sNPFR1 (Root et al. 2011, doi:10.1016/j.cell.2011.02.008).

## 6. Feeding sequence and circuit evidence

### 6.1 Tarsal sugar → stop walking, and leg-triggered PER

- **Two classes of leg sweet GRNs (Thoma et al. 2016, doi:10.1038/ncomms10678):** "the brain-projecting neurons are involved in feeding initiation, whereas the thoracic ganglia-projecting neurons play a role in sugar-dependent suppression of locomotion". The authors found no direct contact between the VNC-terminating GRNs and leg MNs.
- **In BANC:**
  - **Local and ascending GRNs.** The local leg GRNs are types LgLG1a/1b/2/3/4/5-8. The ascending ones are LgAG1-8 and SAch01/02 (80 sensory_ascending cells).
  - **Where leg sugar output goes.** Leg sugar GRNs (293 cells) make 52,447 output synapses, and 94% of them land on VNC neurons:
    - 39% onto VNC interneurons and 39% onto ascending neurons;
    - under 0.5% onto MNs, which agrees with Thoma.
  - **Largest targets:** AN13B002 (4,725 synapses, GABA predicted), AN05B023 (2,932, GABA), AN01B004 (1,754, ACh, one per leg neuromere per side), DNge153 (1,689, GABA), and AN04A001 (1,044, ACh).
  - **AN04A001 is a candidate local route for walking arrest.** It sends 97% of its output inside the VNC, onto leg premotor interneurons and MNs (tergotrochanter, sternal anterior rotator).
  - **AN13B002 is the main leg-to-PER-circuit relay.** It carries most of the 2-hop weight from leg sugar onto Clavicle, Zorro, G2N-1 and Fudog. It is GABA-predicted, so its sign is open.
  - **No short path to the walking command DNs.** 2-hop weights from leg sugar onto BDN2 (DNg100, 0.20), oDN1 (DNg97, 0.41; mainly via AN06B007, GABA) and MDN (0.58) are small. Sugar-evoked stopping is not a 2-hop event in this connectome.
- **Tastekin et al. 2026 (Cell, doi:10.1016/j.cell.2026.08.016; search-result summary only):**
  - leg type LgLG4 likely drives PER through an ascending neuron and suppresses forward walking through another interneuron;
  - a labellar pathway suppresses walking through interneurons that inhibit BDN2 and oDN1.
  - The neuron names were not verified: bioRxiv refused automated fetches.
- **Walking suppresses feeding.** PERin is a pair of VNC interneurons activated by leg mechanosensory input that inhibits feeding initiation. Inhibiting PERin promotes feeding and inhibits locomotion (Mann et al. 2013, doi:10.1016/j.neuron.2013.06.018). PERin is not mapped in BANC.
- **Leg sugar → SEZ relay.** TPN1 has its soma in the metathoracic neuromere and dendrites in the contralateral leg neuropils, receives leg Gr5a input, and projects to the SEZ (Kim et al. 2017, doi:10.7554/eLife.23386). It is not mapped in BANC; AN01B004 is a candidate by position only.
- **After a meal.** Sugar triggers an idiothetic local search, a path-integration loop around the food (Corfas et al. 2019, doi:10.1016/j.cub.2019.03.004).

### 6.2 Labellar sugar → proboscis extension (PER)

Shiu et al. 2022 (doi:10.7554/eLife.79887) reconstructed the pathway in FAFB: "This circuit connects gustatory sensory neurons to proboscis motor neurons through three intermediate layers." The BANC type comes from FlyBase synonyms that cite the Shiu et al. 2024 supplement (`feeding_circuit_neurons.csv` lists the root IDs).

| layer | literature name | BANC type | BANC NT | labellar sugar → this type (direct synapses, % of its input) |
|---|---|---|---|---|
| 2nd | G2N-1 (hunger-modulated) | CB0616 | ACh | 208 (18%) |
| 2nd | Clavicle (hunger/thirst-modulated) | ANXXX462a (FAFB AN_GNG_30) | ACh | 785 (35%) |
| 2nd | Zorro | CB0192 | ACh | 285 (21%) |
| 2nd | FMIn | CB0366 | ACh (1 of 3 cells GABA) | 279 (17%) |
| 2nd | Rattle | CB0499 (right only) | ACh | 79 (4%) |
| 2nd | Usnea (water; neuropeptide-dependent) | CB0008 | GABA | 377 (32%) |
| 2nd | Phantom (sugar + water) | CB0062 | GABA | 485 (35%) |
| 2nd | Fudog (sugar + water) | DNg67 | ACh | 299 (27%) |
| 2nd | Sternum (candidate) | CB0051 | ACh | n/a |
| 3rd | Fdg, feeding command neuron (Flood et al. 2013, doi:10.1038/nature12208) | CB0038 | ACh | 17 (0.4%) |
| 3rd | Bract1/2 (descending) | unmapped | - | - |
| premotor | Roundup | CB0553 | ACh | 2 |
| premotor | Rounddown | DNge080 | ACh | 2 |
| premotor | Roundtree | CB0493 (also CB0807) | ACh | 0 |
| bitter 2nd | Scapula: glutamate; inhibits Roundup and Rounddown | **candidate CB0219** (glutamate; my connectivity match, not a published mapping) | Glu | bitter → CB0219 → Roundtree / Rounddown / Roundup = 11.0 / 7.7 / 3.5 of the 2-hop weight |
| motor | MN9 | MN9 | (glutamate assumed) | 0 direct |

Key published findings:
- **Premotor share.** The three premotor types provide "approximately 13% of the synaptic input onto MN9" in FAFB. In BANC, Roundup (385 synapses) and Roundtree (208) together give 10.5% of MN9's 5,632 input synapses.
- **Necessity.** Silencing single second-order neurons reduced PER; silencing third-order or premotor neurons did not, "consistent with multiple pathways to proboscis motor neurons".
- **Where hunger acts.** Sugar-GRN activation gives more PER in food-deprived than in fed flies; MN9 activation gives the same PER in both states. Hunger therefore acts on the GRNs and on G2N-1 and Clavicle only.
- **Where bitter acts.** Bitter inhibits the pathway at the premotor neurons: Roundup's sugar response falls on co-activation of bitter GRNs, but G2N-1's does not.
- **A BANC hub with no literature name.** CB0393 (ACh) carries the largest 2-hop route from labellar sugar GRNs to MN9 (1.03 of 1.86) and to MN8 (10.2 of 11.5). CB0248 (GABA) is the second-largest target of labellar sugar GRNs (1,204 synapses) and feeds G2N-1, Zorro and Clavicle.

### 6.3 Shiu et al. 2024 (Nature, doi:10.1038/s41586-024-07763-9): whole-brain LIF model

- **Model.** Leaky integrate-and-fire neurons on all 127,400 FlyWire neurons, with signed weights from predicted transmitters and one free weight parameter.
- **Sugar predicts the proboscis MNs.** Activating sugar GRNs drives MN9 and also MNs 6, 8 and 11. Unilateral input drives the contralateral MN9 more strongly than the ipsilateral one.
  - 45 neurons respond to 10 Hz sugar-GRN activation, and 455 to 200 Hz.
  - With the true weights, 100 Hz sugar input activates MN9 in 100% of runs; with shuffled weights, in 1 of 100.
- **Validation screen.** Of 106 SEZ split-GAL4 cell types, 11 were predicted to activate MN9 at 50 Hz, and 10 of those 11 do so optogenetically. 4 of the 95 predicted negatives extend. Accuracy is over 90%.
- **Bitter and Ir94e.** Bitter co-activation inhibits MN6 and MN9. Ir94e activation inhibits PER to 50 mM sucrose but not to 1 M; optogenetics confirmed both predictions.
- **Water.** The sugar and water pathways share 250 of the 377 and 391 neurons they activate. Only 2 neurons are shared between sugar and bitter.
- **Model errors.** The model fails for Phantom (predicted inhibitory; it probably acts by disinhibition through Scapula) and for Usnea (neuropeptidergic). Neuromodulation is outside the model.
- **Use for this project.** The model is a template for the M5 closed-loop checks:
  - activating labellar sugar GRNs in the imported network should drive MN9, MN6, MN8 and MN11 (contralateral MN9 more strongly);
  - adding bitter should silence them;
  - the same body with shuffled labels should fail.

### 6.4 Ingestion and pumping

- **Pump.** Muscles 11 and 12 form the cibarial pump. MN12 dilates the cibarium; MN11 + MN12 together pump at about 6 Hz (Manzo 2012 work, section 4).
- **Ingestion drive.** IN1 are 12 cholinergic local interneurons that link pharyngeal sugar GRNs to the drive to ingest. Sucrose ingestion raises their activity rapidly and persistently in fasted flies, and the response falls with each further feeding bout (Yapici et al. 2016, doi:10.1016/j.cell.2016.02.061). IN1 is not mapped in BANC.
- **Feeding restraint.** Four GABAergic interneurons set a central feeding threshold. Inactivating them causes indiscriminate, excessive intake; their output gates the MNs for meal initiation and consumption (Pool et al. 2014, doi:10.1016/j.neuron.2014.05.006).
- **Pharyngeal salt.** A pharyngeal Ir60b pair alone rejects high salt (Sang 2024).
- **BANC.** Pharyngeal GRNs reach the pump MNs within 2 hops: 2-hop weight 4.7 onto MN11D and 6.0 onto MN12D, mainly through CB0866. Labellar sugar reaches MN12D mainly through CB0055 and CB2403. Crop-entry MNs (CEM, 7) take 15% of their input from sensory neurons (ENS3, anterior digestive tract).

### 6.5 Crop and haemolymph sugar → internal state

- **Peripheral gain.** Starvation acts first on the GRNs. With 6 h of starvation, dopamine acts through DopEcR in Gr5a GRNs; after 24 h or more it does not, and sucrose-evoked spiking does not change (Inagaki et al. 2012, doi:10.1016/j.cell.2011.12.022).
- **Dopamine.** The TH-VUM neuron fires at about 1 Hz in recently fed flies and about 25 Hz after 24 h of food deprivation, and acts through D2R (Marella et al. 2012, doi:10.1016/j.neuron.2011.12.032). TH-VUM is not mapped in BANC.
- **Bitter falls with starvation.** sNPF acting on sNPFR in GABAergic neurons is needed for the drop in bitter sensitivity. Ablating the AKH cells reduces the drop "without affecting sugar sensitivity", and dNPF acts upstream of dopamine for sugar only (Inagaki 2014).
- **Octopamine:**
  - OA-VL neurons fire less tonically after starvation; octopamine and tyramine potentiate bitter GRNs (LeDue et al. 2016, doi:10.1016/j.cub.2016.08.028).
  - Activating OA-VPM4 enhances PER (Youn et al. 2018, doi:10.1371/journal.pone.0198362). OA-VPM4 is in BANC (2 cells).
- **AKH, insulin and the ISNs:**
  - ISNs respond to AKH at picomolar to nanomolar levels. Silencing them raises water intake almost twofold; activating them promotes sugar intake and restricts water intake (Jourjine et al. 2016, doi:10.1016/j.cell.2016.06.046). BANC has 4 ISNs, labelled Ilp3.
  - The AKH cells sit in the corpora cardiaca, outside the CNS. They must be modelled as a hormone.
  - Insulin-producing cells are in BANC (16 `m_NSC_DILP`).
- **Haemolymph sugar sensors:**
  - Gr43a brain neurons respond to 5 mM but not 1 mM fructose. Haemolymph fructose is about 1.9 mM and rises after a meal from 5.8 ± 0.8 to 19.2 ± 1.9 mM. The neurons promote feeding when the fly is hungry and suppress it when sated (Miyamoto et al. 2012, doi:10.1016/j.cell.2012.10.024). BANC candidate: SLP444 (1 cell).
  - Dh44 neurons oscillate at D-glucose levels as low as 5 mM and are needed to choose nutritive sugar after 18 h of starvation (Dus et al. 2015, doi:10.1016/j.neuron.2015.05.032).
  - The CN neurons are a glucose-excited pair that drives the insulin-producing cells and inhibits AKH release via sNPF (Oh et al. 2019, doi:10.1038/s41586-019-1675-4).
- **Gut stretch.** About 5-6 Piezo neurons per fly sense gut and crop distension. Activating them suppresses food intake after a 24 h fast (Min et al. 2021, doi:10.7554/eLife.63049).

### 6.6 Hunger dependence: what a model must reproduce

1. **Sugar threshold.** The sugar PER threshold falls about fourfold from fed to 2-day starved (800 → 200 mM sucrose for equal PER).
2. **Two sites.** Hunger acts at the GRN terminals (dopamine, DopEcR; sNPF) and at two second-order nodes (G2N-1, Clavicle), not at the premotor neurons or MNs.
3. **Bitter.** Bitter sensitivity falls with starvation (sNPF → GABA; AKH-dependent), independently of sugar.
4. **Ingestion.** Ingestion monitoring (IN1) persists in fasted flies and declines with each bout. Gut stretch (Piezo) and haemolymph sugar (Gr43a, CN → insulin) end the meal.
5. **Thirst.** Thirst shifts Clavicle to water and changes the sugar/water balance through the ISNs.

## 7. Implications for the body, sensor and network design

- **Sense devices (label contract, one or more neurons each):**
  - **Taste:**
    - per-tarsomere contact chemosensors (5 per leg, plus the tibia);
    - labellar L, I and S bristles and taste pegs (pegs touch food only when the labellum is open);
    - pharyngeal LSO/VCSO/DCSO sensors driven only by ingested fluid;
    - wing-margin chemosensors.
  - **Mechanosensors:** one mechanosensory channel per taste bristle.
  - **Smell and air:** antennal ORN channels driven by an odour field (ethyl acetate, diacetyl, acetic acid, CO2, geosmin, and so on), plus hygro- and thermosensors.
  - **Selectors:** the BANC columns are `cell_sub_class` (site), `cell_function_detailed` (modality) and `cell_type` (glomerulus or GRN type). The exact values are in `banc_sensory_counts.csv`.
- **Proboscis body:**
  - joints for rostrum protraction/retraction, haustellum extension/flexion, labellar extension and labellar opening, plus a pump and a crop valve;
  - each joint driven by the MNs in section 4, with agonist/antagonist pairs MN9 vs MN1/MN2, MN4 vs MN3, and MN6/MN7 vs relaxation.
  - The body must let the labellum touch the substrate, or the taste pegs never fire.
- **Network import:**
  - **Hidden layer:** the PER pathway types in `feeding_circuit_neurons.csv`, with their BANC edges kept.
  - **Edge-retention checks:**
    - sugar GRNs → G2N-1/Clavicle/Zorro/Usnea/Phantom (17-35% of their input);
    - premotor → MN9 (about 10%);
    - bitter → CB0219 → premotor.
  - **Leg routes:** the leg taste paths go GRN → AN → SEZ (AN13B002, AN01B004, ANXXX470) and stay local in the VNC (AN04A001). Both need the VNC and the neck in the import.
- **Internal state.** Model haemolymph sugar, crop volume and AKH/insulin as body variables that feed the BANC internal-state neurons (ISN, SLP444, IPCs, Dh44). No controller rule should link need to approach.
- **Innate routes.** PER on contact and the innate odour routes (DM1/VA2) should come only from imported connectome edges, so feeding remains learnable and the network keeps the biological innate routes.

## 8. Gaps and uncertainties

- **Thresholds.** No verified EC50 or adaptation time constants for sugar, carbonation, amino acid or pheromone GRNs. Sugar thresholds need Dahanukar 2007 / Hiroi 2002 figure data.
- **Conflicting proboscis assignments.** McKellar 2020 and Schwarz 2017 disagree on MN2 (retraction vs haustellum extension) and on labellar opening (MN7 vs MN8). The MN11V and MN12V muscle assignments are unclear. McKellar is followed here because it tested every positioning muscle by activation and silencing.
- **Pump rate.** The about 6 Hz figure comes from the first author's thesis; the PNAS paper was not read (it returned 403).
- **EM organ counts.** Tastekin et al. counts were read from a low-resolution preprint figure and were not checked against the Cell version.
- **Unmapped names.** Bract, Scapula (CB0219 is a candidate), IN1, PERin, TPN1 and TH-VUM have no BANC identity. The leg sugar → stop-walking interneurons named by Tastekin et al. were not verified.
- **Ovipositor taste.** No receptor data and no BANC neurons.
- **Female only.** BANC lacks the male foreleg pheromone GRN complement; the maleCNS would be needed for males.
- **Missing labels.** BANC has no label for high-salt, carbonation or acid GRNs, and the labellar water labels are left/right asymmetric. Some labellar GRNs may be mislabelled.

## Method notes

- **Queries.** Read-only pandas/pyarrow queries on the archive host, inside a memory-capped scope. Edges were read with pyarrow column selection and filtered with `pyarrow.compute.is_in`. Edge IDs are `root_888`.
- **2-hop weight.** For a GRN group G and target T: the sum over intermediates X of syn(G → X) × syn(X → T) / total input of T, in effective synapses. Direct G → T synapses are reported separately. Transmitter signs are not applied.
- **Name mapping.** Literature → BANC names come from FlyBase anatomy-ontology synonyms (via the EBI Ontology Lookup Service), which cite the Shiu et al. 2024 supplement. The CB0219 = Scapula candidate is my own connectivity match.
- **Citations.** All DOIs were checked against Crossref on 14 Dec 2026. Corrections to DOIs often quoted elsewhere:
  - Weiss et al. 2011 is doi:10.1016/j.neuron.2011.01.001;
  - Dweck et al. 2013 is doi:10.1016/j.cub.2013.10.047;
  - Miyamoto & Amrein 2008 is doi:10.1038/nn.2161.

## References (DOI)

Connectome and models: Bates et al. 2026 10.1038/s41586-026-10735-w; BANC data 10.7910/DVN/7WTH1N; Shiu et al. 2024 10.1038/s41586-024-07763-9; Shiu et al. 2022 10.7554/eLife.79887; Engert et al. 2022 10.7554/eLife.78110; Schlegel et al. 2024 10.1038/s41586-024-07686-5; Dorkenwald et al. 2024 10.1038/s41586-024-07558-y; Sterne et al. 2021 10.7554/eLife.71679; Tastekin et al. 2026 10.1016/j.cell.2026.08.016 (preprint 10.1101/2025.08.25.671814).

Taste organs: Weiss et al. 2011 10.1016/j.neuron.2011.01.001; Park & Carlson 2018 10.1080/01677063.2017.1406934; Jaeger et al. 2018 10.7554/eLife.37167; Vosshall & Stocker 2007 10.1146/annurev.neuro.30.051606.094306; Shanbhag et al. 2001 10.1007/s004410100388; Chen & Dahanukar 2017 10.1016/j.celrep.2017.11.041; Ling et al. 2014 10.1523/JNEUROSCI.0649-14.2014; Hopkins et al. 2023 10.1371/journal.pbio.3002148; He et al. 2019 10.1371/journal.pbio.2006619; Raad et al. 2016 10.1016/j.celrep.2016.04.040; Cury & Axel 2023 10.1038/s41593-023-01332-5.

GRN physiology: Dahanukar et al. 2007 10.1016/j.neuron.2007.10.024; Jiao et al. 2008 10.1016/j.cub.2008.10.009; Hiroi et al. 2002 10.2108/zsj.19.1009; Fujii et al. 2015 10.1016/j.cub.2014.12.058; Moon et al. 2006 10.1016/j.cub.2006.07.024; Moon et al. 2009 10.1016/j.cub.2009.07.061; Cameron et al. 2010 10.1038/nature09011; Chen et al. 2010 10.1523/JNEUROSCI.0627-10.2010; Zhang et al. 2013 10.1126/science.1234133; Dweck et al. 2022 10.1016/j.cub.2022.02.063; Asefa et al. 2024 10.1016/j.isci.2024.110248; McDowell et al. 2026 10.1016/j.isci.2026.115128; McDowell et al. 2022 10.1016/j.cub.2022.06.012; Dey et al. 2023 10.1093/chemse/bjad014; Sang et al. 2024 10.7554/eLife.93464; Thistle et al. 2012 10.1016/j.cell.2012.03.045; Toda et al. 2012 10.1016/j.celrep.2012.05.007; Kallman et al. 2015 10.7554/eLife.11188; Miyamoto & Amrein 2008 10.1038/nn.2161; Bray & Amrein 2003 10.1016/S0896-6273(03)00542-7; Masek & Keene 2013 10.1371/journal.pgen.1003710; Ahn et al. 2017 10.7554/eLife.30115; Tauber et al. 2017 10.1371/journal.pgen.1007059; Fischler et al. 2007 10.1038/nature06101; Sanchez-Alcaniz et al. 2018 10.1038/s41467-018-06453-1; Ganguly et al. 2017 10.1016/j.celrep.2016.12.071; Steck et al. 2018 10.7554/eLife.31625; Aryal et al. 2022 10.1016/j.cub.2022.01.060; Mi et al. 2021 10.1038/s41467-021-23490-5; Ganguly et al. 2021 10.1073/pnas.2110641118; Rimal et al. 2019 10.1016/j.celrep.2019.01.042; Zhang et al. 2016 10.1016/j.neuron.2016.07.013; Sanchez-Alcaniz et al. 2017 10.1038/ncomms14192.

Motor: McKellar et al. 2020 10.7554/eLife.54978; Schwarz et al. 2017 10.7554/eLife.19892; Gordon & Scott 2009 10.1016/j.neuron.2008.12.033; Manzo et al. 2012 10.1073/pnas.1120305109; Rajashekhar & Singh 1994 10.1002/cne.903490410 (muscle names, via McKellar; not read).

Feeding behaviour and state: Thoma et al. 2016 10.1038/ncomms10678; Mann et al. 2013 10.1016/j.neuron.2013.06.018; Kim et al. 2017 10.7554/eLife.23386; Flood et al. 2013 10.1038/nature12208; Yapici et al. 2016 10.1016/j.cell.2016.02.061; Pool et al. 2014 10.1016/j.neuron.2014.05.006; Corfas et al. 2019 10.1016/j.cub.2019.03.004; Bidaye et al. 2020 10.1016/j.neuron.2020.07.032; Inagaki et al. 2012 10.1016/j.cell.2011.12.022; Inagaki et al. 2014 10.1016/j.neuron.2014.09.032; Marella et al. 2012 10.1016/j.neuron.2011.12.032; LeDue et al. 2016 10.1016/j.cub.2016.08.028; Youn et al. 2018 10.1371/journal.pone.0198362; Jourjine et al. 2016 10.1016/j.cell.2016.06.046; Min et al. 2021 10.7554/eLife.63049; Miyamoto et al. 2012 10.1016/j.cell.2012.10.024; Dus et al. 2015 10.1016/j.neuron.2015.05.032; Oh et al. 2019 10.1038/s41586-019-1675-4; Chen et al. 2023 10.1038/s41593-023-01281-z.

Smell, humidity, temperature: Couto et al. 2005 10.1016/j.cub.2005.07.034; Hallem & Carlson 2006 10.1016/j.cell.2006.01.050; de Bruyne et al. 2001 10.1016/S0896-6273(01)00289-6; Dobritsa et al. 2003 10.1016/S0896-6273(03)00094-1; Semmelhack & Wang 2009 10.1038/nature07983; Root et al. 2011 10.1016/j.cell.2011.02.008; Dweck et al. 2013 10.1016/j.cub.2013.10.047; Stensmyr et al. 2012 10.1016/j.cell.2012.09.046; Grosjean et al. 2011 10.1038/nature10428; Ai et al. 2010 10.1038/nature09537; Silbering et al. 2011 10.1523/JNEUROSCI.2360-11.2011; Prieto-Godino et al. 2017 10.1016/j.neuron.2016.12.024; Min et al. 2013 10.1073/pnas.1215680110; Suh et al. 2004 10.1038/nature02980; Jones et al. 2007 10.1038/nature05466; Kwon et al. 2007 10.1073/pnas.0700079104; Enjin et al. 2016 10.1016/j.cub.2016.03.049; Knecht et al. 2016 10.7554/eLife.17879; Knecht et al. 2017 10.7554/eLife.26654; Marin et al. 2020 10.1016/j.cub.2020.06.028; Gallio et al. 2011 10.1016/j.cell.2011.01.028; Budelli et al. 2019 10.1016/j.neuron.2018.12.022; Ni et al. 2013 10.1038/nature12390.
