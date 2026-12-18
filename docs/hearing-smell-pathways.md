# Hearing, smell and echolocation pathways (NAO, hexapod)

Status: offline only (MuJoCo-free probe, synthetic worlds). Nothing is deployed.
Branch `feat/biomimetic-hearing-smell`, on top of the visual-pathway framework
(`aarnn-pathways`, 7b70b035).

## What is built

Receptor organs run body-side at audio or ultrasonic rate in `aarnn-embodiment`,
because a 1 ms runtime step cannot resolve microsecond ITDs or echo delays. Their
labelled output cells are the network's sensors (`{device}.{receptor}.{k:04}`). The
pathways themselves are network-side (`aarnn-pathways` audition / olfaction / sonar),
and they are selected by the body's devices. A body without mics, sonar or an odour
organ selects exactly what it did before.

| Robot | Sense | Body-side (aarnn-embodiment) | Network-side (aarnn-pathways) |
|---|---|---|---|
| NAO / NAO+ | hearing | ERB gammatone cochlea, IHC, AN fibres (high/medium/low SR, phase locking), CN bushy/stellate/octopus/DCN, MSO coincidence (ITD), LSO with MNTB inhibition (ILD) | IC space map (opponent, commissural inhibition) → deep SC; ICC → (VNLL/DNLL) → MGBv → A1 L4 (+L2/3, interneurons at Standard) |
| NAO+ | smell | nose in the head, sniff-sampled epithelium, one receptor type per ORN, Hill dose–response with adaptation | glomeruli: PG, (ET), tufted, mitral; granule cells; piriform L2 + FS; olfactory tubercle D1/D2 MSNs; cortical amygdala and LEC stubs; VTA DA driven by energy gain |
| NAO | sonar | chest sonar head with beam patterns, multi-ray echoes (spreading, 40 kHz absorption, reflection), bat-style FM-FM delay-tuned cells | MGB FM-FM → AC range map; IC echo-space (EI) → deep SC |
| hexapod+ | hearing | tympanal pair (cricket pressure-difference ear) or Johnston's organ (option `audition.insect_hearing`) | AN1/ON1, LN2–LN5 → DNa02/DNp09 (tympanal); AMMC B1/A1 → WED, no motor seed (JO) |
| hexapod+ | smell | antennal ORNs (fly odour code shared with the fly bodies) | AL uPNs and LNs → MB calyx KCs (APL) and LH → approach/avoid MBONs (plastic KC synapses), PAM/PPL1 DANs |
| hexapod | sonar | as NAO, with the HC-SR04-like head | **CROSS-SPECIES GRAFT (default):** bat range map → LAL avoidance → steering/backup DNs. Option `sonar.mode = tympanal_detect`: moth-like A1/A2 detection, no range |

The insect sonar default is a graft from bats. Its cells carry `cross_species: true`,
and the fragment's meta says so. A UI label for the graft is not done yet.

## Measurements

Core depth, probe `examples/hearing_smell_probe.rs`, template `aarnn_rust/network.json`.

**Working**

- **Tonotopy:** for tones from 0.25 to 4 kHz, the best band in ICC, MGBv and A1 L4 is
  ordered with frequency (Spearman ρ = 1.0 in all three).
- **MSO ITD tuning, measured from the cells (dichotic, ITD only):** across 36 MSO cells,
  the designed best ITD and the measured best ITD correlate at r = 0.88. The MSO
  population prefers contralateral-leading ITDs.
- **IC space map (free field, Brown–Duda head shadow):** 14/14 cells respond. Designed
  versus measured azimuth centroid gives r = 0.98. The hemifield index rises
  monotonically from −0.11 at −90° to +0.13 at +90°.
- **NAO sonar range map:** objects at 0.3 / 0.5 / 0.8 / 1.2 / 1.8 m code as 0.34 / 0.54
  / 0.86 / 1.33 / 1.91 m. There is no response at 2.4 m.
- **NAO echo azimuth:** echo-space L/R rates are 20.8/10.0 Hz at +35°, 19.2/17.5 Hz at
  0° and 9.2/20.0 Hz at −35°.
- **Hexapod graft range map:** objects at 0.1 / 0.2 / 0.4 / 0.8 / 1.5 / 3.0 m code as
  0.08 / 0.21 / 0.40 / 1.06 / 1.65 / 2.81 m.
- **Tympanal ears:** AN1 L/R is 61/41 Hz at +60°, 69/60 at 0° and 52/70 at −60°. ON1
  follows the same pattern, and LN4 shows the same side bias.
- **Glomerular maps:**
  - NAO+ mitral cells: 1–4 of 24 active per odour, with recruitment rising with
    concentration (1 → 5 cells over two decades).
  - Hexapod uPNs: map correlation 0.31 between odours.

**Not working yet (open)**

1. **Runaway activity in inhibition-heavy loops.** With every sensor silenced, all cells
   are at 0 Hz, so nothing fires intrinsically.
   - Hexapod: spontaneous ORN input (8 Hz) drives uPNs to about 110 Hz, KCs to 181 Hz
     (KC sparseness 100 % rather than 5–10 %), APL and MBONs above 270 Hz, and the DNs
     to about 180 Hz.
   - NAO+: the bulb (tufted tonic 2.0, then granule cells at 320 Hz) and the cortex
     sustain 100–400 Hz.
   - Combined NAO network: the SC brainstem saccade cells also run at about 300 Hz, so
     HeadYaw pins at −119.5° even in silence. Emergent sound orienting is therefore NOT
     shown.
   - Suspected causes: strong inhibition onto Izhikevich cells at dt = 1 ms, and
     `w_drive_hz` calibrated at 20 Hz while the presynaptic cells fire at 100–300 Hz.
     The next step is a w_drive recalibration against measured rates.
2. **Odour learning is not shown.**
   - Hexapod over 12 closed-loop trials: plastic and frozen runs are identical (4/12
     found each), because the MBONs are saturated.
   - NAO+ OT conditioning: the plastic run's MSN rate fell from 372 to 18 Hz for both the
     paired and the unpaired odour. That change is not odour-specific. The frozen run
     stayed at 372 Hz.
3. **Hexapod sonar avoidance:** sonar-on and sonar-ablated runs are identical (5 contacts,
   37.7 % of the time touching), because the DNs are saturated. Hexapod echo azimuth is
   weak: the two receivers are parallel and 48 mm apart.
4. **LSO ILD tuning is noisy.** At ±20 dB the sign is right; between those levels it is
   not monotonic.
5. **Not run yet:** Standard/Detailed tiers, the Johnston's-organ option and the moth
   option.

## Costs per 2 ms frame (this laptop, shared CPU)

| | Network (2 × step_sync) | Audio periphery | Odour | Sonar per ping |
|---|---|---|---|---|
| NAO+ Core (725 cells, 9.2 k syn) | 4.9–5.6 ms | 2.6–2.8 ms (4 cochleae incl. rear) | 10–13 µs | 1.5 ms (NAO 0.1 s period) |
| hexapod+ Core (222 cells, 1.7 k syn) | 1.1–1.4 ms | 0.13 ms | 9 µs | 2.6 ms (60 ms period) |

Odour sampling is negligible. Both the NAO brainstem and the network exceed real time
at 2 ms frames on this machine. Both are network-side work. The brainstem runs each ear
independently, so the ears can be split across threads.

## Counts (cells per stage, Reflex / Core / Standard / Detailed)

`hearing_smell_probe --tests counts --depth <d>` prints them. Totals:

| Body | Reflex | Core | Standard | Detailed |
|---|---|---|---|---|
| NAO+ hidden / sensors / synapses | 454 / 133 / 4.0 k | 725 / 215 / 9.2 k | 2037 / 631 / 33.7 k | 5588 / 2083 / 163 k |
| hexapod+ hidden / sensors / synapses | 222 / 117 / 1.7 k | 222 / 117 / 1.7 k | 864 / 371 / 11.7 k | 2596 / 1251 / 64.9 k |

## World support (simulation_environment, branch `feat/hearing-smell-world`)

- **`odour_field.hpp`:** the same plume model as `aarnn-embodiment` (bit-identical burst
  hash). It reads sources from the fly bodies' `nm_odours:` description tag and uses
  17 odorants.
- **`sonar_rays.hpp`:** converts a Lidar range image into ray hits with normals.
- **`HexapodHearingSmellKit.proto`:** an opt-in device kit for the hexapod's
  `extensionSlot`. It adds the mics and a 16 × 6 ray sonar Lidar.
- **Not done:** the controller and runtime wiring that streams microphone PCM, ray hits
  and air samples to a network-side periphery rig. This is the live I/O change and an
  owner decision.

Existing note: in `HexapodRobot.proto` both ultrasonic DistanceSensors are rotated +90°
about z, so they look to the robot's left, not forward.

## References

- Brown & Duda 1998
- Grothe, Pecka & McAlpine 2010
- Pollak et al. 2003
- Winer & Schreiner 2005
- Suga & O'Neill 1979
- Wenstrup & Portfors 2011
- Roeder 1967
- Fullard 1998
- Schöneich, Kostarakos & Hedwig 2015
- Kamikouchi et al. 2009
- Mori & Sakano 2011
- Wilson & Sullivan 2011
- Ikemoto 2007
- Gaudry et al. 2013
- Aso et al. 2014
- Hige et al. 2015
- Honegger et al. 2011
- Roberts 1923
- Csanady 1973
- Murlis et al. 1992
