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

## Runaway activity: root cause and fix (18 Dec)

Measured per stage and connection type with the probe (`rest` reports the mean E and I
drive per cell from the measured presynaptic rates; `diag_inhibition` is a one-cell
micro-test). Four causes were found, one after another:

1. **Per-type biology was ignored without `growth3d`.** `hidden_neuron_bio()` returns
   None under `cfg(not(growth3d))`, so every cell ran the template's global biology.
   Deployments build with `growth3d,morpho`. All numbers below are from `growth3d`
   builds.
2. **Net-then-split E/I summation** (found by the visual-pathways agent, fixed in
   150cee1b). Inhibition counted at 0.53 of nominal whenever excitation won.
3. **Forward-Euler overshoot under inhibition.** At runtime layer depth 0, a presynaptic
   spike's whole kernel charge lands in one 1 ms step. One inhibitory spike calibrated
   at 24 mV/ms@100 Hz is a −240 mV/ms one-step pulse. That pulse drives v past the lower
   root of the Izhikevich quadratic, where 0.04v²+5v+140 is strongly positive, and the
   cell catapults into a spike.
   - Strongly inhibited cells fired, e.g. uPN at 133 Hz with E 0.9 / I −50 mV/ms, and
     mitral cells at 95 Hz with E 0.2 / I −154 mV/ms.
   - Feedback inhibition (LN→PN, granule→mitral, APL→KC, IBN→EBN) therefore acted as
     excitation.
   - In an offline replica of the kernel, a constant −200 mV/ms is stable; the one-step
     transients are not.
   - Two fixes, used together:
     - The runtime opt-in `inhibitory_reversal_mv`, a GABA-A reversal (this branch,
       `runtime:` commit). A net inhibitory input becomes a conductance
       g = −I/(v_rest−E), integrated semi-implicitly, so it shunts towards E = −75 mV
       and never past it (Kaila 1994). The framework writer sets it on every type. The
       naive explicit form, I·(v−E)/(v_rest−E), is itself unstable (>500 Hz).
     - Runtime layer depth 1, which spreads each spike's charge over τ = 5 ms with the
       same step-sum. This is the framework's `runtime_depth`.
   - Neither fix alone is enough. At depth 0 with the reversal, the catapult stops, but
     one-step conductance pulses lose most of their charge: E6+I24 still fires at
     48.8 Hz against 52.8 Hz for E6 alone. At depth 1 without the reversal, v still
     reaches −106 mV.
   - Depth 0 also inflated excitation: E 6 mV/ms@100 Hz fires 52.8 Hz at depth 0 and
     22.4 Hz at depth 1.
4. **Suprathreshold unitary EPSPs in few-input stages.** `w_drive_hz` calibrates the
   mean drive at a design rate. When a cell has only 4–8 presynaptic cells, one
   presynaptic spike becomes suprathreshold, and the cell relays instead of
   integrating. Examples:
   - PN→KC was 22.6 raw, a 27 mV EPSP;
   - M/T→granule fired the LTS granule cell outright.

   The fix sets these weights from literature unitary EPSPs, so the cell needs
   co-active inputs:
   - PN→KC: about 4 mV (Gruntman & Turner 2013);
   - PN→LHN: about 7 mV (Jeanne & Wilson 2015);
   - M/T→granule: about 3 mV, with 12 partners (Schoppa et al. 1998);
   - tufted/piriform→OT MSN: 5–7 mV (sub-threshold; Wesson & Wilson 2010).

The homeostat played no part:
- the intrinsic threshold homeostasis runs only at layer depth ≥ 2;
- synaptic rate homeostasis runs only while plasticity is on;
- synaptic scaling strength is 0 in the designed snapshots.

The OpenCL kernel does not implement `inhibitory_reversal_mv` yet.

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

1. **Runaway activity: fixed at its root** (see the section above). Rest rates in Hz
   (Core, growth3d, 2 s, all sensors at spontaneous rates; columns: depth 0 legacy →
   depth 1 + reversal → plus unitary-EPSP calibration; literature range):

   | stage | before | d1 + rev | + unitary | target |
   |---|---|---|---|---|
   | hexapod uPN | 133 | 5.0 | 5.1 | 1–10 (Wilson 2004) |
   | hexapod LN | 252 | 20.5 | 21.0 | 2–15 (Seki 2010) |
   | hexapod KC | 184 | 16.5 | 0.62 (15 % > 1 Hz) | <1 (Turner 2008) |
   | hexapod LHN | 180 | 14.5 | 4.5 | 0–10 (Jeanne 2015) |
   | hexapod MBON | 234 | 22.8 | 3.5 | 2–25 (Hige 2015) |
   | hexapod DNa02 / MDN | 106 / 55 | 1.2 / 0 | 3.3 / 0 | 0–20 |
   | NAO+ mitral / tufted | 95 / 100 | 0.1 / 3.2 | 0.1 / 3.4 | 1–20 / 1–25 |
   | NAO+ granule | 329 | 18.1 | 3.4 | 0–2 (Cazakoff 2014) |
   | NAO+ piriform L2 / FS | 196 / 502 | 0.7 / 4.9 | 0.8 / 6.0 | 0–5 / 2–30 |
   | NAO+ OT MSN | 199 | 10.2 | 2.7 | 0–5 (Wesson & Wilson 2010) |
   | NAO+ A1 L4 / basket | 90 / 262 | 4.8 / 24 | 4.8 / 24 | 0–10 / 2–25 |
   | NAO+ EBN / IBN / OPN | 101 / 132 / 45 | 38 / 8.5 / 34.5 | 11 / 10 / 49 (d1bac730 hubs) | ~0 / ~0 / 60–200 |

   The last column is on the visual agent's d1bac730 hubs. Its brainstem rows are
   that agent's to calibrate. The mitral rest rate is still low, and VTA DA cells have
   no tonic pacemaking (0 Hz against 1–8 Hz).

   Closed loop at depth 1 + reversal, before the unitary calibration:
   - Tympanal ears are now cleanly lateralised: AN1 L/R 20/6 Hz at +60° and 6/20 at
     −60°, against 61/41 and 52/70 before.
   - NAO tonotopy: ρ = 1.0 / 1.0 / 0.9 for ICC / MGB / A1.
   - MSO ITD: r = 0.86.
   - IC space map: r = 0.98.
   - NAO sonar range: 0.34–1.94 m for objects at 0.3–1.8 m.
   - The silence control is clean: the head stays at 0° rather than pinning at
     −119.5°. Emergent sound orienting is still not shown: the head stays within 0.1°
     for sources at ±30–80°, and the saccade integrators sit at 0 Hz.
   - The LSO ILD curve is still not monotonic (L/R 18/20 at −20 dB, 26/22 at +20 dB).
2. **Odour learning is not shown yet** (depth 1 + reversal, before the unitary
   calibration):
   - Hexapod over 12 closed-loop trials: plastic 5/12, frozen 6/12.
   - NAO+ OT conditioning:
     - plastic, paired: CS+ 16.3→5.9 Hz, CS− 13.8→5.6 Hz;
     - plastic, explicitly unpaired: 16.3→4.6 and 13.8→4.7 Hz;
     - frozen: 16.3→14.4 and 13.8→13.4 Hz.

     The plastic decline is non-associative and not odour-specific. The cause was
     `aarnn_plasticity_w_max` 0.4 clipping the initial MSN weights. The probe now uses
     0.8, with the sub-threshold MSN inputs.
3. **Hexapod sonar avoidance is not shown:** sonar on gives 6 contacts with 36.8 % of
   the time touching; ablated gives 6 contacts and 38.6 %. The probe now logs the
   range → LAL → DN chain rates and the mean outputs, to locate the break. Hexapod echo
   azimuth is weak: the two receivers are parallel and 48 mm apart.
4. **Not run yet:** the Standard and Detailed tiers, and the moth option
   (`sonar.mode=tympanal_detect`). The `jo` test needs
   `--option audition.insect_hearing=johnstons_organ`; with the default tympanal ear it
   aborts.

## Costs per 2 ms frame (this laptop, shared CPU)

| | Network (2 × step_sync) | Audio periphery | Odour | Sonar per ping |
|---|---|---|---|---|
| NAO+ Core (725 cells, 9.2 k syn) | 4.9–5.6 ms | 2.6–2.8 ms (4 cochleae incl. rear) | 10–13 µs | 1.5 ms (NAO 0.1 s period) |
| hexapod+ Core (222 cells, 1.7 k syn) | 1.1–1.4 ms | 0.13 ms | 9 µs | 2.6 ms (60 ms period) |

The runtime fixes cost little. Eight concurrent rest runs on a loaded machine
(load about 38 on 16 cores) gave, in network ms per frame:

| | depth 0 | depth 0 + reversal | depth 1 | depth 1 + reversal |
|---|---|---|---|---|
| NAO+ | 11.4 | 11.1 | 12.2 | 11.8 |
| hexapod+ | 2.1 | 2.2 | 2.0 | 2.2 |

That is about +3–7 % for depth 1 on the NAO+, and nothing measurable for the reversal.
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
- Kaila 1994
- Gruntman & Turner 2013
- Jeanne & Wilson 2015
- Schoppa et al. 1998
- Cazakoff et al. 2014
- Wesson & Wilson 2010
- Turner et al. 2008
- Seki et al. 2010
- Honegger et al. 2011
- Roberts 1923
- Csanady 1973
- Murlis et al. 1992
