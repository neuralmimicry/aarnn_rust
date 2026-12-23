<!--
SPDX-FileCopyrightText: masterkiga
SPDX-License-Identifier: MIT
-->

# Local changes to the vendored simulation_environment code

The files here are copied from simulation_environment at the commit in `SE_COMMIT`. This
file lists what has been changed here since, so the changes can be carried upstream or
re-applied after a re-vendor.

## Graded photoreceptors (`fly_senses.hpp`)

**Why.** Fly photoreceptors R1-R8 do not fire action potentials. Light sets a graded
membrane potential, and the terminal releases histamine tonically in proportion to it. The
vendored encoder turned each photoreceptor into a Weber-adapting rate (up to 100 Hz real)
and then into a phase-accumulator spike train. That delivered at most one bit per brain
frame: about 17 Hz model per channel, almost regardless of luminance, with no
phototransduction delay or bandwidth.

**What.** `FlySenses::set_photoreceptor_io(PhotoreceptorIo::graded, photon_noise, seed)`
changes how the photoreceptor channels work. Each one runs a `GradedPhotoreceptor`, and
`take()` returns its depolarisation as a level from 0 to 255 (0 = dark rest, 255 = +60 mV).
The default is `PhotoreceptorIo::spike`, which leaves the original encoder bit for bit
unchanged. Every other organ is unchanged.

The model runs in real fly time on its own 0.25 ms clock. Each step:

1. **Photon absorption** (`photon_noise` on). The cell absorbs a Poisson number of photons at
   `kPrPhotonsPerS` (3e5/s) x luminance. Dim light arrives as discrete quantum events, and
   bright light is smooth.
   - This is shot noise only. The bumps' own amplitude and latency variability is not
     modelled, so the noise is a lower bound.
2. **Weber-like gain control.** The adapting background A follows the absorbed intensity
   with a time constant of 0.3 s. The signal is z = I / A^0.85, a partial Weber law.
3. **Dead time.** z is delayed by a pure dead time d.
4. **Band-pass.** The delayed signal goes through a 5-stage first-order cascade. Its peak
   time equals the measured impulse-response time to peak t_p.
5. **Saturation.** The filtered signal z' becomes y = z' / (1 + z'). The membrane potential
   is V = -65 mV + 60 mV x y.

Kinetics:

- **R1-6.** t_p and d adapt with the background. t_p falls from 40 ms (BG-4) to 20 ms (BG0)
  and d from 25 ms to 10 ms, interpolated in log intensity.
- **R7/R8.** Same model, with t_p and d multiplied by `kPrInnerSlow` = 1.5 (provisional,
  see below).

Absolute light level: renderer luminance 1.0 stands for BG0 (provisional, see below).

Photon noise is on by default, in both `set_photoreceptor_io` and `fly_pair_world`. Shot
noise is physical. `--photon-noise off` is a test switch only (the contrast test uses it as
a reference); runs meant to show the fly's vision keep it on.

The network side (`examples/fly_pair_brains.rs`, `Runner::set_graded_sensory_rates`) reads
the level as tonic release:

- release = level / 255 x 100 Hz real (35.4 Hz model) spike-equivalent events;
- it goes through the photoreceptor synapses on every substep;
- no random floor is added.

The mean drive equals the old encoder's. The photoreceptor synapses are histaminergic, and
the imports sign histamine inhibitory. Light therefore hyperpolarises the lamina monopolar
cells, which gives the sign inversion. Those cells are graded in the bio configs.

`fly_pair_world --photoreceptor-io graded|spike [--photon-noise on|off]` selects the mode.
fly_pair_brains passes its own `--photoreceptor-io` (default graded) to the world, so the
two ends always agree.

**Sources** (retrieved from PubMed):

- Juusola M, Hardie RC (2001). Light adaptation in Drosophila photoreceptors: I. Response
  dynamics and signaling efficiency at 25 °C. J Gen Physiol 117:3-25.
  [doi:10.1085/jgp.117.1.3](https://doi.org/10.1085/jgp.117.1.3).
  - Log-normal impulse response.
  - t_p about 40 ms at the dimmest background, halving to about 20 ms at the brightest.
  - 3-dB cut-off saturating near 25 Hz.
  - Dead time about 25 ms falling to about 10 ms.
  - Dark rest -60 to -75 mV; saturating impulse responses of 60 mV or more.
  - Light-adapted plateau 25-40 mV.
  - BG0 is about 3e6 photons/s, of which the cell detects about a tenth. Information
    saturates near 3e5 absorbed photons/s.
- Fuortes MG, Hodgkin AL (1964). Changes in time scale and sensitivity in the ommatidia of
  Limulus. J Physiol 172:239-263.
  [doi:10.1113/jphysiol.1964.sp007415](https://doi.org/10.1113/jphysiol.1964.sp007415).
  - The cascade of first-order stages as a photoreceptor filter.
- Wardill TJ et al. (2012). Multiple spectral inputs improve motion discrimination in the
  Drosophila visual system. Science 336:925-931.
  [doi:10.1126/science.1215317](https://doi.org/10.1126/science.1215317).
  - R7/R8 feed slow, low-frequency signal into R1-6 and the LMCs.
  - Without R7/R8, R1-6 and LMC responses are briefer.
- Hardie RC (1989). A histamine-activated chloride channel involved in neurotransmission
  at a photoreceptor synapse. Nature 339:704-706.
  [doi:10.1038/339704a0](https://doi.org/10.1038/339704a0).
  - Histamine opens a chloride channel on the LMCs, so they hyperpolarise in light.
- Juusola M, Uusitalo RO, Weckström M (1995). Transfer of graded potentials at the
  photoreceptor-interneuron synapse. J Gen Physiol 105:117-148.
  [doi:10.1085/jgp.105.1.117](https://doi.org/10.1085/jgp.105.1.117).
  - Tonic histamine release set by the mean photoreceptor depolarisation. The model's
    release is linear in depolarisation; the contrast-enhancing terminal transients
    described there are not modelled.
- Schnaitmann C et al. (2018). Color processing in the early visual system of Drosophila.
  Cell 172:318-330.
  [doi:10.1016/j.cell.2017.12.018](https://doi.org/10.1016/j.cell.2017.12.018).
  - R7 and R8 inhibit each other directly through HisCl1 histamine receptors. That
    interaction is the connectome's (R7-R8 synapses), not this model's.

**Provisional parameters.** Both are accepted for now and kept as named constants, so a
measurement can replace them in one place.

- `kPrInnerSlow` = 1.5, R7/R8 kinetics relative to R1-6.
  - This is an assumption: no Drosophila R7/R8 measurement was found.
  - The basis is Wardill et al. 2012, which is qualitative only: R7/R8 add slow,
    low-frequency signal, and without them R1-6 and LMC responses are briefer.
  - Their smaller rhabdomeres, and so fewer absorbed photons, are not modelled.
- Renderer luminance 1.0 = BG0, the brightest measured background of Juusola & Hardie 2001
  (`kPrLogBright` = 0, `kPrPhotonsPerS` = 3e5 absorbed photons/s at luminance 1.0). The
  arena is lit as daylight.

**Known error.** Below BG-2 the partial Weber law (exponent 0.85) gives a higher adapted
plateau than measured: 12 mV at BG-4, against the few mV in Juusola & Hardie 2001. Dim scenes
therefore depolarise R1-6 too much. In the static two-fly arena (noiseless, mean over the
last 0.4 s of 0.8 s) the median photoreceptor sits at level 121-122, near the BG0 plateau.
3.7 % of the female's channels and 11.9 % of the male's sit below the BG-2 plateau level
(85). That shaded minority is where the error applies.

**Other assumptions.**

- No UV in the renderer: R7 and pale R8 use the blue channel (as before).
- 8-bit levels: one step is 0.235 mV.

**Tests.** `tools/fly-pair-mujoco/tests/photoreceptor_contrast_test.cpp`.

- It checks t_p, cut-off and plateau against Juusola & Hardie 2001.
- It compares contrast coding of the graded I/O with the spike encoder, as the brain
  receives each one.

## Per-individual eye lattice (`fly_senses.hpp`)

**Why.** The compiled eye is one generic lattice: the NeuroMechFly eye, 721 ommatidia per
eye. Each connectome is one individual, and its optic lobes have their own number of
cartridge columns. In a complete import, photoreceptors in columns beyond 721 got no light.

**What.**

- `FlySenses::set_eye_ommatidia(pale)` gives this fly's eyes: the pale flag of every
  ommatidium of each eye. The vector sizes are the ommatidium counts. Without it, both eyes
  are the compiled table, unchanged bit for bit.
- `configure()` sizes the per-eye luminance buffers from those counts. An eye channel whose
  ommatidium the eye does not have stays dark.
- `resolve()` accepts eye labels past the compiled table,
  `dros_s_eye_{l|r}_{id}_{r16|r7|r8}` with id 721 and up. They join that eye's group, so a
  per-individual lattice can carry more ommatidia than the table. Malformed eye labels stay
  unknown.
- The R7/R8 spectral split uses the lattice's pale flags.

The lattice files are written by `examples/fly_eye_lattice.rs` from a complete import's
vision report, and loaded by `fly_compound_eye.hpp` (`EyeLattice::load`). See the comments
there for the method.

**Tests.** `tools/fly-pair-mujoco/tests/compound_eye_tests.cpp` (per-individual lattice
files): round trip of the compiled table, an extra ommatidium kept and sampled, channels past
the table mapped only when the eye has them, malformed files and labels refused.

## Hearing, cVA and song (feat/fly-pair-hearing-cva)

- `fly_senses.hpp`:
  - cVA (`kCva`, `"cva"`) in the odour table; `or67d` and `or65a` ORNs take it (EC50 bases
    1e-6 and 3e-5).
  - Near-field sound inputs `FlySenseInput::sound_mm_s` / `sound_hz`
    (`[side][kSoundCarriers]`), with `jo_band_gain` and `kJoSoundPerMmS`. Johnston's organ
    zones A, B and D add the band-weighted sound to their vibration drive.
- `fly_sense_tables.hpp`: regenerated by `scripts/gen_fly_body_tables.py` (at `SE_COMMIT`)
  from `docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv` of this repository,
  which adds the Or67d and Or65a groups (326 groups, 4838 channels).
- `fly_wings.hpp`: the song mechanics, off by default (`FlyWingMuscles::set_song`), so the
  fleet keeps the flight-only wing; with it off every output is unchanged. Below flight power
  each wing follows its own side's muscles: b1/b2 extend it and iii1/iii3/iii4 fold it, the
  steering muscles set the extended wing's static offset and the phasic ones' twitches
  (1 ms rise, 4 ms decay, song-only state) ring its 240 Hz hinge resonator (pulses), hg1 with
  sub-flight power sustains a 150 Hz sine; flight power overrides it.
  `WingEnvelope` gains `vibration`, `extension`, `ring_rad`, `ring_hz`, `offset_*`;
  `wing_force` is zero for a vibrating wing; `rest_pose` and `folded_wing_pose` pose a wing
  that is not in flight.

## MN muscle targets by bilateral consensus (feat/fly-pair-complete, 23 Dec 2026)

**Why.** In BANC v888, 61 leg MNs carry a `peripheral_target_type` that disagrees with their
curated `manc_cell_type`. Leg MN complements are bilaterally symmetric. So a disagreement
found on one side only is most likely an error in matching neurons between datasets, while
one found on both sides is systematic. The clearest systematic case: T2/T3 MNs that BANC
calls `femur_reductor` are matched to "Pleural remotor/abductor MN" on both sides (lm 2,
rm 4, rh 2, plus lh 3 in a sibling type). Because of that error, the female rm leg had no
MN for ThC yaw +.

**What.**
- `fly_body_tables.hpp`: only the `kMnOutputs` rows changed. They were regenerated by
  `scripts/gen_fly_body_tables.py` at `SE_COMMIT`, which reproduces the previous file byte
  for byte from its own inputs. The BANC rows come from this repository's importer
  (`crates/aarnn-connectome-import`, `fly_motor::resolve_target` and `consensus_keys`).
  - A curated MANC type replaces BANC's target only when the same (BANC target, neuromere)
    -> MANC target disagreement appears on both the left and the right.
  - Otherwise BANC's target is kept. An automated match (`auto:`) never overrides it.
  - Result: 26 of the 61 rows were switched and 35 were kept (plus 1 automated match, kept).
  - The male CNS rows are unchanged (no peripheral target, no conflicts).
- `../../fly_ltm_units_table.hpp` (this repository): regenerated by
  `scripts/gen_ltm_units.py` from the same tables. It lists 95 long tendon muscle MNs, up
  from 92: the three T3 "ltm MN" that BANC called accessory tibia flexor.
- The network snapshots are byte-identical to `target/flyc/nets_v6` (MN labels carry no
  muscle).
- The per-MN record (both columns, the chosen muscle, the deciding rule and the reason) is
  the import's `banc_tables/mn_target_conflicts.csv` and the report's `checks.mn_target`
  (`target/flyc/nets_v7_mnfix_b`).

**Known gaps (not forced).**
- Some left/right asymmetries remain. Counts per leg are given as lf rf lm rm lh rh:
  - TiExt 2 2 2 2 4 3
  - TaDep 1 2 4 3 5 3
  - AccTiFlx 13 13 11 12 9 10
- Femur reductor counts stay above MANC's 1 per side in T2/T3. Counts per leg are
  6 6 4 2 2 3, with 4 in lm against 2 in rm.
- The male CNS's own counts are no clean reference either. In lh: TiFlx 9, AccTrFlx 8,
  TrFlx 1.
- MANC MN types: Cheong et al. 2026 eLife 13, PMID 42474298, doi:10.7554/eLife.96084.

## Front-leg tibia flexion calibrated to Azevedo 2020 (feat/fly-pair-complete, 23 Dec 2026)

**Why.** The musculoskeletal tibia flexor unit (`LFTibia_flex_93434`, Ozdil et al. 2026:
68 uN peak, a 0.014-0.015 mm arm) gives about 1 uN mm of FTi flexion, and every flexor MN of a
leg (14-19) split it equally. Azevedo et al. 2020 (eLife 9:e56754, PMID 32490810,
doi:10.7554/eLife.56754) measured the front leg: "close to 100 uN of force at the tip of the
tibia" (Results; Fig. 1F one pull of ~85 uN), with the probe "near the end of the tibia,
giving a lever arm of 417 +- 7 (s.d.) um" (Methods, mechanical stimulation, tibia at about
90 degrees to the femur). That is 41.7 uN mm, about 40 times the model's, and twice the FTi
torque clamp (20 uN mm). The Methods tie the 417 um lever to the mechanical-stimulation set-up;
the active pulls of Fig. 1 state neither lever nor angle, and the text notes their force "may
be slightly underestimated". The implied range is 85-100 uN at 0.417-0.518 mm (the probe at
the tip of this body's 0.518 mm front tibia): 35.4-51.8 uN mm.

**What (front legs; the middle and hind legs follow in the next section).**
- `fly_body.hpp`: front-leg tibia flexor MNs get a motor-unit class (`FlexorClass`,
  `MnSpec::flexor_class`):
  - fast: BANC `tibia_flexor_Fast`;
  - intermediate: every other `tibia_flexor_muscle` MN (male CNS: all, it has no fast
    annotation);
  - slow: `accessory_tibia_flexor_muscle` MNs (distal femur, muscle 41). Azevedo identified
    one of the 8-9 MNs there as slow; the others take the class of the fibre region they
    share (an inference).
  Each class gets its own share of the muscle, split equally among that class's MNs on the
  leg: single-spike tip force x class count (fast 10 uN x 1, intermediate 1 uN x 3.5, slow
  0.1 uN x 8.5; Azevedo 2020 Results, Fig. 4 and Discussion), 0.697 / 0.244 / 0.059. Derived:
  it assumes one twitch-to-tetanus ratio for all classes. A class absent on a leg passes its
  share to the intermediate class (male: the fast share is carried by his 5 Ti flexor MNs).
  The classes' kinetics follow (`MnKinetics` fast / intermediate / slow).
- `fly_muscles.hpp`: on the front legs the flexor unit's force is scaled
  (`front_tibia_flexor_gain`, 41.7x) so that every flexor MN fully active, at FTi 90 degrees,
  isometric, gives 100 uN x 0.417 mm = 41.7 uN mm (male x r^4 = 25.0). The arm curve and
  tendon path are the musculoskeletal model's. The muscles' torque limit on front FTi
  (`leg_muscle_torque_limit`) is raised to the top of the range, 51.8 uN mm (male 31.1); the
  world widens the MuJoCo actuator's ctrlrange to match. The motor rating
  (`max_torque_model`, 20 uN mm) is left as it was: it still scales the joint campaniform
  sensilla and the test bench's posture drive.

**Known gaps.** No tetanic force by class in Drosophila; the male CNS has no fast/intermediate
annotation (his recruitment order is not represented); the accessory flexor has its own tendon
in the fly but shares the flexor unit's geometry here; the extensor and the other leg muscles
are not calibrated (leg-muscle proposal); T2/T3 flexors: next section.

## Middle- and hind-leg tibia flexion scaled by femur geometry (feat/fly-pair-complete, 23 Dec 2026)

Flagged [S/E]: scaled and estimated, not measured. Leg-muscle proposal item (a), approved.

**Why.** No middle- or hind-leg tibia force measurement was found. Every leg reuses the front
leg's musculoskeletal flexor unit, so the T2/T3 flexors kept the uncalibrated ~1 uN mm (FTi
flexion 0.047 of the 20 uN mm clamp against extension 0.522).

**What.**
- `fly_body.hpp`: the flexor classes (`FlexorClass`, `tibia_flexor_class`, was
  `front_tibia_flexor_class`) apply on every leg, by the same annotations. BANC annotates
  `tibia_flexor_Fast` on lm, lh and rh (not rm, where the fast share passes to the intermediate
  class), and accessory tibia flexor MNs on every leg. This is an inference from shared
  annotation; Azevedo recorded the front leg only. The classes' kinetics follow, as on the front
  legs.
- `fly_muscles.hpp`: `tibia_flexor_gain(Leg)` scales the unit to a per-segment target
  (`tibia_flexor_target_uNmm`): every flexor MN fully active, at the unit's 90 degree
  calibration angle (the left-front angle moved to the leg by its neutral offset), isometric.
  - Front: 41.7 uN mm, measured (Azevedo 2020, previous section).
  - Middle and hind: the front leg's x femur length x r^2. The flexor fills the femur, so its
    force goes as the cross-section and, for the same fibre architecture, its torque capacity
    as its volume.
  - This body's femora (CTr to FTi and collider radius, NeuroMechFly v2 rig / S): front 0.705 x
    0.0597 mm, middle 0.784 x 0.0584 mm, hind 0.836 x 0.0734 mm. L r^2 is x1.064 (middle) and
    x1.793 (hind): 44.4 and 74.7 uN mm female (male x r^4: 26.6 and 44.8).
  - Range bound (the alternative rule: the front leg's 100 uN at the tip of each leg's own
    tibia, 0.667 and 0.684 mm): 66.7 and 68.4 uN mm.
- `leg_muscle_torque_limit`: FTi on every leg is limited at the front leg's headroom (0.518 /
  0.417 = x1.242) over its target: 51.8 / 55.1 / 92.9 uN mm female, 31.1 / 33.1 / 55.7 male.
  The world widens the actuator ctrlrange to match. The rating (20 uN mm) is unchanged.
- Check (`foot_adhesion_tests fti_cal`, feet/leg_cal): all flexor MNs full give 41.69 / 44.37 /
  74.74 uN mm female and 25.00 / 26.61 / 44.82 male, each within 0.1 % of its target, below
  its limit.

**Known gaps.** The scaling rule is an estimate. The middle-leg range bound (66.7) passes its
limit (55.1), so a sensitivity run at the bound must raise the limit with it. The male CNS has
no fast annotation on any leg.

## Middle-leg trochanter depression calibrated to Zumstein 2004 (feat/fly-pair-complete, 23 Dec 2026)

Leg-muscle proposal item (b), approved.

**Why.** On the middle legs the tergotrochanter MNs (the jump muscle TTM's pool) drove the
front leg's sterno-tergo-trochanter extensor units uncalibrated, and shared them with the
sternotrochanter MNs. The pool gave 4.6 uN mm on the CTr, against the 30 uN mm clamp.

**Source.** According to PubMed, Zumstein et al. 2004 (J Exp Biol 207:3515-3522, PMID
15339947, doi:10.1242/jeb.01181) built "a sensitive strain gauge setup, which measures the
forces produced by tethered flies through their mesothoracic legs". The abstract reports:
- "The peak force produced by the main jumping muscle of female flies" is 101 +- 4.4 uN,
  8.2 ms to the peak.
- The peak is "not affected significantly by altering the leg angle (femur-tibia joint angle)
  in the range of 75-120 degrees".
- Their take-off model gives 274 uN (137 uN per leg), and "the measured and calculated forces
  agree to within 40 %".

The 40 % agreement holds only for 101 uN against 137 uN per leg (36 % apart; 101 against 274
would be 63 % apart), so 101 uN is taken per leg [M]. This reading is from the abstract: per leg
versus both legs is NOT verified from the full text. The journal page shows the abstract only
and the paper is not in PMC (checked 23 Dec 2026). Range bound: 50.5 uN, if both legs pressed
the gauge.

**Lever, from this body's geometry** (`target/flyc/scripts/tdt_takeoff.py`, the arena as
committed):
- The take-off posture: the rest pose (NeuroMechFly v2 neutral) with the middle leg's pad held
  on the rest floor plane (0.548 mm below the CTr; male 0.482). The femur-tibia angle is swept
  over Zumstein's 75-120 degrees, and the CTr pitch is solved to keep the pad down.
- A vertical pad force then has a lever about the CTr pitch hinge of 1.37 mm (75 degrees) to
  1.83 mm (120 degrees), female.
- At the middle of the range (97.5 degrees: CTr pitch +0.177 rad and FTi -0.292 rad from
  neutral; femur 27 degrees above the horizontal) the lever is 1.63 mm. The male's is x0.880,
  Froude-similar, at the same angles.
- The levers are longer than the 0.5-0.8 mm first assumed: in this sprawled stance the pad
  sits 1.4-1.8 mm out from the CTr axis.

**What.**
- `fly_body.hpp`: `MnSpec::tdt` marks middle-leg MNs whose peripheral target is
  `tergotrochanter_extensor_muscle`. That is 4 per side in each dataset:
  - BANC: 2 PDMN, the TT MN, and one MesoLN_dorsal_3 that BANC sends to the tergotrochanter;
  - male CNS: TTMn, the Tergotr. MN and 2 STTMm.
- `fly_muscles.hpp`: `jump_gain()` scales the TTM pool's share of the two units. Fully active
  together at the take-off posture, isometric, the pool gives 101 uN x 1.628 mm = 164.4 uN mm
  on the CTr pitch (female; male x r^4: 98.6). The units' own force-length and arm curves set
  the torque at other postures. The sternotrochanter MNs that share the units keep their
  uncalibrated share (2.5 uN mm).
  - Range: 138-185 uN mm (75-120 degrees); 69-92 uN mm at 50.5 uN.
- `leg_muscle_torque_limit`: the middle legs' CTr pitch and roll limits are the TTM pool's
  calibrated torque on each at take-off x1.242:
  - pitch 204.2 uN mm (male 122.5);
  - roll 118.6 uN mm (male 71.1). The front-leg units also roll the femur, by 95.4 uN mm at
    full drive.
- Check (`foot_adhesion_tests fti_cal`, jump_cal.csv): the pool full gives 164.43 uN mm, 101.0
  uN at the pad, on both sides and in both sexes (male 68.8 uN), within 2 % of the target and
  below the limit.

**Known gaps.**
- The TTM's motor supply. If the TTM is driven by the TTMn alone (the giant-fibre pathway), a
  TTMn-only escape gets a quarter of the pool, 25.2 uN at the pad (male 17.2), because the pool
  shares equally among its 4 MNs. The tables send 4 MNs per side to the muscle, so the pool,
  not the TTMn, carries the measured force.
- The roll torque is the front-leg unit's. There are no T2 musculoskeletal data (D19).
- The take-off posture is this body's sprawled rest stance, not a measured jump posture.
- No T2/T3 trochanter data for the front-to-hind comparison: the front and hind CTr are
  unchanged.

## Femur reductor (leg-muscle proposal item c): left inert

The coordinator asked for the femur reductor's sign to be checked against the muscle's
attachments in Soler et al. 2004 (Development 131:6041-6051, PMID 15537687,
doi:10.1242/dev.01527). On 23 Dec 2026 only the abstract was accessible: the journal page
requires access, and the paper is not in PMC. The sign stays unverified, and the
`femur_reductor_muscle` MNs stay inert ("direction not tabled").

## Other proposal items, recorded with no change (23 Dec 2026)

- (d) Middle and hind promotors: there are no T2/T3 tergopleural promotor MNs, so no puller is
  added without an MN (Cheong et al. 2026, doi:10.7554/eLife.96084).
- (e) TiTa, (f) the tibia extensor, (g) Wang et al. 2025 passive stiffness: no change.
