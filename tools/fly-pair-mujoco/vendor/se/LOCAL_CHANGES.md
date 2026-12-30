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
- (e) TiTa, (f) the tibia extensor, (g) Wang et al. 2025 passive stiffness: no change. (TiTa
  was later calibrated: see "ThC protraction and retraction, tarsal depression and levation,
  CTr roll: capacities" below.)

## Afferent I/O: one input per afferent, renewal trains, no encoder floor (feat/fly-pair-complete, 23 Dec 2026)

**Why.** Each sensory channel drove all of its afferents with one spike train (one tarsal
bristle channel feeds about 98 BANC cells), so a population fired in lockstep. On top of that,
`examples/fly_pair_brains.rs` added a random spike to every binary input (p 0.01 per frame,
0.08 when the whole frame was silent): about 14 Hz real of noise on every afferent channel,
free feet included, more than the RA bristle's 5 Hz tonic rate in stance. Neither is
biological. Coordinator decisions, 23 Dec: one train per afferent, the floor removed, no
keep-alive put back in its place.

**What.**
- Importer (`aarnn-connectome-import`, `[io] afferent_inputs = true` in both fly configs): every
  spiking channel with afferents gets one input node per afferent, labelled
  `<channel>@<cell id>`, feeding that cell alone (transduction weight 20 x its share). Eye
  channels and channels without an afferent stay one node each. BANC: 870 channels split into
  15,287 per-afferent nodes; male CNS: 849 into 16,364. `spike_io.input_strategy` becomes
  "threshold" (pass-through).
- `fly_senses.hpp`: `AfferentTrains { phase, renewal }` (`set_afferent_trains`, before
  `configure`). The labels of one channel share its transduction (the first leads; the others
  follow its rate). In renewal mode each afferent has its own train: a Poisson process with a
  dead time tau, hazard r / (1 - r tau) outside the dead time (so the mean rate is r and the
  interval CV is 1 - r tau), r tau capped at 0.9, seeded per afferent from its label (64-bit
  FNV-1a) and the run's seed, so runs stay reproducible. Phase mode keeps the old deterministic
  phase accumulator.
- `fly_pair_world.cpp`: `--afferent-trains phase|renewal` and `--afferent-seed N` (each fly's
  seed is the run's xor its sex); the physics trace header records both.
- `fly_pair_brains.rs`: the random floor is gone; afferent bits pass through as they come. The
  sensors trace becomes `fly-pair-sensors-v2` (sparse spike indices and graded levels). A
  checkpoint written by the floor encoder is refused on resume. Warns when a per-afferent
  network runs without `--afferent-trains renewal`.
- Tests (`tests/afferent_trains_tests.cpp`, 23 Dec on the fly job host: all passed): the train alone at 5,
  50, 150, 300 and 420 Hz (rate within 3 %, no interval under the dead time, CV within 0.05 of
  1 - r tau, never two spikes in a frame); 200 per-afferent Or67d labels at rest (all resolve,
  199 follow the first, mean 8.02 Hz per afferent at the 8 Hz spontaneous rate, pair
  coincidences 1.02 x chance where one shared train gives 169 x, reproducible with a seed,
  another seed differs, phase mode keeps the rate). Importer `bio::` tests (8) and the
  fly_pair_brains tests (no random floor, sparse rows) pass.

**ESTIMATED: the dead time, 1.0 ms real [E].** PubMed searches on 23 Dec 2026 for a measured
refractory period of an insect mechanoreceptor or chemoreceptor afferent found none. A Poisson
process with a dead time is the usual form
(e.g. Clifford & Ibbotson 2000, Vis Neurosci 17:207, doi:10.1017/s0952523800172037, insect
motion-sensitive neurons): that source is for the form, not the value. 1 ms is longer than a
brain frame (0.71 real ms), so a frame never stands for two spikes.

**Heterogeneity not modelled.** The afferents of a channel share one rate function (the same
threshold and gain); only their timing is independent. No distribution of per-afferent
thresholds or gains was found to draw from.

**Spontaneous rates (the world's, now the only background input).** With the floor gone, an
afferent at rest fires at its modality's spontaneous rate in `fly_senses.hpp`:

| Modality | Spontaneous rate (real Hz) | Status |
|---|---|---|
| Olfactory receptor neurons (Or42b, Or92a, Or59b, Or42a, Or67d, Or65a) | 8 | [E], not verified: the receptor-specific spontaneous rates of Hallem & Carlson 2006 (Cell 125:143, PMID 16615896, doi:10.1016/j.cell.2006.01.050) are not in the abstract, and no full text was reached |
| CO2 (Gr21a) | 2 | [E], same |
| Hygroreceptors (Ir68a, Ir40a) | 5 | [E], same |
| Gustatory receptor neurons | 1 | [E], same |
| Bristles, campaniform sensilla, chordotonal hook/club | 0 | at rest without stimulus (no spontaneous rate is set) |
| Tonic proprioceptors (hair plates, chordotonal claw) | their set-point sigmoids | not a spontaneous rate: they report the posture |

**Encoder gains: no change (coordinator, 23 Dec).** The data reached do not support raising
any gain (real Hz; r10 in-loop rates, tarsus down / up, female (male)):

| Channel | Onset / phasic | Tonic | Adaptation | r10 down / up |
|---|---|---|---|---|
| brs_ta_0 tarsal bristle, RA | 305 at contact onset | 5 | tau 20 ms | brs_ta (_0 + _1) 49 / 0.7 (22 / 0.1) |
| brs_ta_1 tarsal bristle, SA | 60 | 20 | tau 2 s | (in the brs_ta row) |
| tbt_ta taste-bristle mechano | as RA, distal tarsus | 5 | tau 20 ms | 26 / 0.7 (12 / 0) |
| cs_ta tarsal CS (TaTa bending) | up to 420 | up to 180 at saturation | tau 100 ms, Hill n 3 | 26 / 0.2 (52 / 0.4) |
| cs_trd/trv/fe/ti joint CS | same law, threshold 0.005 / 0.03 of max torque | up to 180 | tau 100 ms | ti 77 (119), trd 69 (112), fe 43 (68), trv 15 (14) |
| hp hair plates | none | 150 sigmoid near the range limit | none | 4 (20) / 0 |
| feco claw | none | 120 sigmoid, tiled set points (fix 2, 24 Dec: each direction over its own half, silent near 90 deg; section below) | none | 60 / 60 |
| feco hook | 200 x velocity above 100 / 600 deg/s (fix 1, 24 Dec: flexion 5, extension 50 deg/s; section below) | none | tau 50 ms | 2.4 (4) |
| feco club | 200 x high-passed vibration | none | tau 20 ms | 8 (14) |

Verifiable (according to PubMed): large stick-insect tibial CS "adapted completely (or fired
at a low level, <10 Hz) during the hold phase" (Zill et al. 2024, PMID 38166479,
doi:10.1152/jn.00414.2023); cockroach tibial CS are phasico-tonic with adaptation and
hysteresis (Ridgel et al. 2000, PMID 10798724, doi:10.1007/s003590050436); a Drosophila
thoracic bristle bursts at deflection and then adapts slowly (Corfas & Dudai 1990, PMID
2154560, doi:10.1523/JNEUROSCI.10-02-00491.1990); locust leg hairs (Newland 1991,
doi:10.1242/jeb.155.1.487). Not verifiable (values only in figures of paywalled PDFs or not
reached): the phasic peaks and adaptation time constants of all of the above, Zill et al. 2025
(PMID 40331748), hair-plate and FeCO spike rates (no Drosophila FeCO spike recordings; Mamiya
2018 is calcium imaging). The 2 ms brain frames do not cap the encoders: one spike per input
per frame is 1414 real Hz, the highest encoder rate about 420.

**Flight decoder threshold: no change (kPowerOn 0.05, coordinator 23 Dec).** Support: DLMs
fire at about 5 Hz in flight (wing beat about 200 Hz) (Iyengar & Wu 2014, J Neurogenet, PMID
25159538, doi:10.3109/01677063.2014.957827); power output rises with the asynchronous flight
muscles' firing frequency (Gordon & Dickinson 2006, PNAS, PMID 16537527,
doi:10.1073/pnas.0510109103; no full text reached); Harcombe & Wyman 1977 (PMID 409808,
doi:10.1152/jn.1977.40.5.1066; no abstract). The threshold, about 1 Hz real, is a fifth of
the flight rate.

**Known gaps.** The dead time and the chemosensory spontaneous rates are estimates; no
per-afferent heterogeneity.

## Middle and hind leg muscles on their own leg geometry (feat/fly-pair-complete, 23 Dec 2026)

Derived [D] from the model's own geometry; no T2/T3 musculoskeletal data exist (D19).

**Why.** The musculoskeletal model (Ozdil et al. 2026) has muscles on the left front leg only.
Every other leg reused the front leg's moment-arm and tendon-length curves, moved by the leg's
neutral offset, so a hind-leg muscle acted on the hind DOFs with front-leg arms. That gave the
wrong muscle function on T2/T3. On the hind leg, the sternal anterior rotator (a swing muscle,
Azevedo et al. 2024 Fig. 4c) had a fore-aft arm of -0.0106 mm, so it retracted the leg. The
pleural remotor's arm was -0.0005 mm and the adductor's +0.0012 mm. The hind ThC protraction
capacity at full drive was 0.01 uN mm. The near-zero capacity was a modelling artefact, so it is
fixed at the source rather than by overriding numbers (coordinator, 23 Dec).

**What.**
- `scripts/gen_leg_muscle_tables.py` (new) writes `vendor/se/fly_leg_muscle_tables.hpp` (new,
  generated): `kLegMuscles[2][kMuscleCount]` (middle, hind; same struct and unit order as
  `kMuscles`) and `kThcForeAftW` (below). Its inputs, read as data, are the musculoskeletal XML
  and the female `body_spec.json`. Each front-leg muscle-tendon unit is mounted on the middle
  and hind legs' own chains, taken from the model file's own LM/LH bodies, with the LF joint
  convention and body_spec's neutral angles and ranges:
  - a site on a leg segment keeps its place in that segment's frame: the segment axis (coxa:
    ThC to CTr; trochanter and femur: CTr to FTi) is turned onto the leg's own and stretched to
    the leg's own segment length; tibia sites are unchanged;
  - a site on the thorax (an origin) is carried about the ThC socket by R_leg(neutral)
    R_lf(neutral)^T and moved to the leg's own socket;
  - the length range and optimal fibre length scale with the unit's neutral length
    (L0_leg / L0_lf); peak force, force-length and force-velocity are the unit's.
- The script recomputes the left front leg first and must reproduce `kMuscles` (worst
  difference 1.9e-11 mm). It then checks function: on T2/T3 each ThC unit of an Azevedo swing
  class must protract and each of a stance class must retract (the sign of its fore-aft arm). It
  exits 1 on a failure.
- Two other mounting rules were tried. "coxa" (every site in the coxa frame) failed the function
  check: stance muscles protracted. "rigidrim" (ThC insertions not stretched) passes, with hind
  protraction 1.44 uN mm instead of 0.81; it is a sensitivity alternative, not used.
- Result, female, every unit at F0 at neutral, before any gain:

  | Leg | Protraction (uN mm) | Retraction (uN mm) | Main fore-aft arms (mm) |
  |---|---|---|---|
  | Middle (lm) | 0.86 | 7.74 | |
  | Hind (lh) | 0.81 | 6.01 | anterior rotator +0.0247, adductor +0.0422; posterior rotator -0.0324, pleural remotor -0.0314 |

- The fore-aft (protraction) axis of a leg is n = (r x x) / |r x x|, with r the ThC-to-TiTa
  vector at neutral and x the body's long axis. The protraction torque is w . tau_ThC, where
  w = A^-1 n and A maps the ThC yaw, pitch and roll joint rates to angular velocity at neutral.
  w (yaw, pitch, roll): front (0.310, -0.438, -0.951), middle (0.139, -0.129, -1.001), hind
  (0.411, -0.384, -1.011).
- `fly_muscles.hpp`: `muscle_geometry(m, leg)` selects the leg's own unit. `FlyLegMuscles`
  uses it everywhere (`lf_offset` is then 0). The tibia flexor gain (`tibia_flexor_gain`) and the
  TTM gain (`jump_gain`, the middle leg) are recomputed on their own leg's geometry; their
  targets are unchanged. `FlyLegMuscles::geometry(u)` and `lever_mm(u, d, q)` give a unit's own
  arm to the tests.
- Front leg: the model's own, unchanged. Reported only: its sternal anterior rotator has a
  fore-aft arm of -0.0031 mm at neutral, against its swing class. The group gain below is taken
  over the whole group.

**Known gaps.** The per-leg units are derived from front-leg anatomy carried onto the T2/T3
skeleton; the muscles of T2/T3 differ in the fly (no T2/T3 promotor MNs, item (d) above). The
Rust body generator (`tools/drosophila-body`, `body_spec.json`) and so the Webots PROTOs do not
carry the per-leg geometry yet: Webots still reuses the front leg's.

## ThC protraction and retraction, tarsal depression and levation, CTr roll: capacities (feat/fly-pair-complete, 23 Dec 2026)

Approved by the coordinator on 23 Dec (r15 = r14 + these capacities, one change at a time).
Labels: [M] measured, [E] estimated (scaled or inferred), [D] derived from a model.

**Why.** On the own leg geometry (previous section) the muscles act the right way, but their
force is the model's uncalibrated F0. Test A (stand_a2: standing height in the clearance pose)
needed about -1.8 uN mm of hind ThC pitch (capacity -0.3) and +1.6 uN mm of hind TiTa
(capacity 1.1). No ThC or TiTa torque has been measured in Drosophila, so the capacities are
scaled from the nearest measurements.

**Values (female, uN mm real, every MN of the group fully active, at neutral, isometric; male
x r^4).**

| Quantity | Front (T1) | Middle (T2) | Hind (T3) | Label | Source (according to PubMed) | Scaling law |
|---|---|---|---|---|---|---|
| ThC protraction (swing group) | 12.7 | 17.5 | 21.2 | [M] scaled, so [E] | Owaki, Duerr & Schmitz 2023, eLife, PMID 37703327, [doi:10.7554/eLife.85275](https://doi.org/10.7554/eLife.85275): stick insect (Carausius morosus) middle-leg protractor coxae up to about 58 uN m (Fig. 2A, read off the plot, about +-20 %; 2 V 50 Hz bursts, possibly submaximal). Femur length 11.7 mm: Dallmann et al. 2017, Proc R Soc B, PMID 29187626, [doi:10.1098/rspb.2017.1755](https://doi.org/10.1098/rspb.2017.1755) | x (femur length / 11.7 mm)^3; this body's femora 0.705 / 0.784 / 0.836 mm (geometric similarity: force ~ cross-section, torque ~ L^3) |
| ThC retraction (stance group) | 25.6 | 35.2 | 42.7 | [M] scaled, so [E] | Owaki 2023: retractor coxae up to about 117 uN m (Fig. 2B, same caveats) | as above |
| TiTa depression | 7.77 | 10.6 | 14.3 | [E] | Azevedo et al. 2024, Nature, PMID 38926570, [doi:10.1038/s41586-024-07389-x](https://doi.org/10.1038/s41586-024-07389-x), Fig. 4 (X-ray holographic nanotomography, T1): tarsus depressor 14 fibres (5 MNs); tibia flexor 26 + accessory 29 = 55 fibres. The front tibia flexor's 41.7 uN mm (Azevedo 2020, "Front-leg tibia flexion" above) | 41.7 x fibres / 55 x lever ratio (front tibia over femur collider radius, 0.0437 / 0.0597 = 0.732); T2/T3 x tibia length x r^2 (x1.365, x1.841), the tibia flexor's rule |
| TiTa levation | 4.44 | 6.06 | 8.17 | [E] | Azevedo 2024 Fig. 4: tarsus levator 8 fibres (1 MN) | as above |
| CTr roll, low bound | 2.6 | 0.12 | 0.12 | [D] x2 margin | Goldsmith et al. 2024, Bioinspir Biomim, PMID 39332442, [doi:10.1088/1748-3190/ad80ec](https://doi.org/10.1088/1748-3190/ad80ec): inverse dynamics of a to-scale Drosophila model (Drosophibot II), quasi-static, no joint stiffness, Fig. 5A trochanter-femur rotation: front up to about 1.3, middle and hind about 0.06 uN mm | the requirement x2 |
| CTr roll, high bound | 22.0 | 23.4 | 39.4 | [E], speculative | Azevedo 2024 Fig. 4: femur reductor 29 fibres (6 MNs), function unknown | 41.7 x 29 / 55; T2/T3 x femur length x r^2 (x1.064, x1.793) |
| CTr roll, central (used) | 7.56 | 1.68 | 2.17 | [E] | the geometric mean of the bounds | sqrt(low x high) |

NeuroMechFly's front-leg replay (Lobato-Rios et al. 2022, Nat Methods, PMID 35545713,
[doi:10.1038/s41592-022-01466-7](https://doi.org/10.1038/s41592-022-01466-7)) reaches about
+-10 uN mm of CTr roll, depending on its controller gains: inside the bounds, not used.

**Mechanism (`fly_muscles.hpp`).**
- ThC: each leg's ThC units are grouped by Azevedo 2024 Fig. 4c. Swing (reach): the
  tergopleural and pleural promotors, the sternal anterior rotator and the sternal adductor.
  Stance (power): the sternal posterior rotator and the pleural remotor/abductor. One force gain
  per group and leg (`calibrate_thc`) makes the group, every MN fully active, give the target
  about the leg's fore-aft axis (`kThcForeAftW`). The units' relative strengths and arm curves
  are the model's; yaw, pitch and roll follow from them.
- TiTa: the tarsal depressor and levator MNs drive the TiTa directly (no musculoskeletal unit),
  each 1/pool of its target (`tita_target_uNmm`, `tarsal_muscle`). The long tendon muscle keeps
  the D27 drive.
- CTr roll: a roll-only torque gain per direction on the trochanter units with that roll arm at
  neutral (`calibrate_ctr_roll`), raising each direction's capacity to the target, never
  lowering it. Their pitch torque and tendon lengths stay the model's. The femur reductor MNs
  stay inert (no tabled direction; its "posterior deflection" is not the long-axis roll).
  `NM_FLY_CTR_ROLL=model|low|central|high` selects the level (default central).
- Limits (`set_limits`): on the ThC DOFs, TiTa and CTr roll, the torque limit is the larger of
  the motor rating (and `leg_muscle_torque_limit`) and x1.242 (the front FTi's headroom) over
  what every MN of the stronger direction gives at neutral, so a calibrated torque is not
  clipped. The rating still scales the joint campaniform sensilla and the bench's posture drive.
- `fly_pair_world.cpp` logs each fly's targets and gains at start ("leg capacities").

**Why the central CTr roll value.** CTr roll is the weakest estimate: no roll torque or roll
muscle is known. The low bound is what the leg needs (inverse dynamics, x2). The high bound
assumes the femur reductor rolls the femur with the tibia flexor's force per fibre, which is
speculative. The bounds span two orders of magnitude, so the central value is their geometric
mean (the middle on a log scale). Tests A and the closed loop are run at all three levels; an
outcome that only the high level gives is flagged, not adopted.

**Checks (fly job host, `target/flyc/scripts/job_r15_build.sh`, 23 Dec).**
- `gen_leg_muscle_tables.py` regenerates `fly_leg_muscle_tables.hpp` byte for byte.
- `foot_tests fti_cal` (now also `cap_cal`, `target/flyc/feet/cap_cal_r15/<level>/cap_cal.csv`):
  0 failed checks at model, low, central and high. Every ThC group gives its fore-aft target
  within 2 % and is not clipped; every TiTa pool gives its target within 2 % below its limit;
  every CTr roll direction reaches its target.
- The FTi totals are unchanged on the own geometry (female 41.69 / 44.37 / 74.74, male 25.00 /
  26.61 / 44.82 uN mm, front / middle / hind).
- ThC gains (female; male the same): front protraction x7.76, retraction x2.81; middle
  protraction x114.28 (lm, 2 MNs) and x23.33 (rm, 3 MNs), retraction x4.95; hind protraction
  x30.58, retraction x7.68. The implied tendon force per Azevedo 2024 ThC fibre (swing 33,
  stance 25 fibres) is 9.6 to 53 uN, at or below the tibia flexor's 35 to 97.5 uN per fibre at
  neutral, so the gains do not ask more of a fibre than the calibrated tibia flexor gives.
- CTr roll at central: front + x1.54, - x29.41; hind - x4.28. The middle legs' model capacity
  (18.4 / 11.5 uN mm) is already above the target, so their gain stays x1.
- The middle CTr roll torque limit is now the 30 uN mm motor rating: on its own geometry the
  middle trochanter muscle's roll is 7.02 uN mm at neutral (95.4 with the front arms).
- TTM: 164.43 uN mm about the FTi (101.0 uN at the pad) female, 98.61 male, unchanged.

## TiTa direction check (tarsus_depressor_B): no sign error, table unchanged (23 Dec 2026)

The coordinator asked whether `tarsus_depressor_B` on the front legs had the wrong sign.
- Kinematics (`target/flyc/scripts/tita_kinematics.py`, both bodies, all 12 legs): +TiTa moves
  the tarsal tip down towards the substrate and towards the tibia's flexor side on every leg
  (for +0.05 rad, lf -0.0072 mm and lh -0.0100 mm in z, real). No TiTa axis is mirrored in the
  MJCF, so + is depression on every leg, as the direction table has it (D56).
- The MN: `MN:tarsus_depressor_B:L:720575941720492346` has the BANC cell type
  tarsus_depressor_B but the BANC peripheral target `tarsus_levator_muscle`. The table follows
  the peripheral target (the consensus rule in "MN muscle targets by bilateral consensus"), so it
  drives the levator. The same holds on rf for
  `tarsus_depressor_retro_tarsus_depressor:R:720575941560573608`.
- This is a conflict between two BANC annotations, not a sign error. Against Azevedo 2024 Fig. 4
  (one tarsus levator MN per T1 leg), the cell-type naming (one levator per leg) agrees better
  than the peripheral targets (two levators on lf). The table is not changed: binding follows the
  data's own rule. It is flagged for the binding review, and the nets are unchanged.

## Abdominal MNs: inert, a documented gap (23 Dec 2026)

The abdomen hinge stays passive with its stiffness unchanged: 29.8 uN mm/rad (2.98e-8 N m/rad,
female, ESTIMATED; `tools/drosophila-body/src/fly.rs`), inside the literature range of
1.5-6e-8 N m/rad (coordinator: do not raise it). The abdominal MNs (BANC 168, male CNS 214) stay
inert (`abdomen_direction_untabled`): no abdominal muscle or direction is known for them (FAbG is
unpublished). Abdominal posture is therefore
passive only. Recorded as a gap in the I/O binding report.

## IFM activation, thorax drive, unfold state and per-wing clutch (`fly_wings.hpp`; P1-P4, r16, 23 Dec 2026)

Before this change the wingbeat started when the power-MN drive passed 0.05 (about 1 Hz brain)
and then gave BOTH wings the full flight envelope and lift whatever their fold state; the
extension state acted only in song. The coordinator approved P1-P4 (P4 changed: no AND across
the wings). Labels: [M] measured, [E] estimated, [D] derived or a design choice.

| Item | Value | Label and source |
|---|---|---|
| Power-MN rate estimate | mean spike trace through a first-order low-pass, tau 200 ms real | [D] about ten spikes of the 24 power MNs at the ON rate; short against the 0.442 s rise it feeds (adds about 0.2 s). Fed the raw spike traces, A rectified their ripple and settled up to 30 % above the mean, so the beat started at 1.70 (male) / 1.85 (female) Hz real; now within 4 % (2 % is the spike drive's own 2 ms sampling) |
| IFM activation A: rise / fall tau | 0.442 / 1.79 s real (was 0.44 / 1.79), on the rate estimate | [M] as the mechanical-power kinetics after a step in MN rate, Gordon & Dickinson 2006 Fig. 1d, PMID 16537527, doi:10.1073/pnas.0510109103; as the Ca2+-like integrator [E] (no in-vivo IFM Ca2+ tau is published). The old comment called them Ca2+ kinetics: fixed. |
| Power linear in Ca2+ | A sets power | [M] Lehmann, Skandalis & Berthe 2013, PMID 23486171, doi:10.1098/rsif.2012.1050 |
| Thorax drive ON | A >= u(2.2 Hz real) = 0.0389 | [D from M] lowest individual mean DLM rate in sustained flight (4.25 +- 0.9 Hz overall), Iyengar & Wu 2014, PMID 25159538, doi:10.3109/01677063.2014.957827 |
| Thorax drive OFF | A < u(1.2 Hz real) = 0.0212 | [D from M] the top of the grooming-burst DLM rates (mean ISI^-1 0.4-1.2 Hz), Lee, Iyengar & Wu 2019, PMID 30982417, doi:10.1080/01677063.2019.1581188 |
| Opener | b2 (= pa3) | [M] Card & Dickinson 2008, PMID 18203989, doi:10.1242/jeb.012682 |
| Folder | iii1 | [E] Melis 2023 thesis (as cited in fly_body.hpp) |
| Neither | b1, b3, i2, iii3 (and iii4, hg1) | tonic in flight [M] Lindsay, Sustar & Dickinson 2017, PMID 28132816, doi:10.1016/j.cub.2016.12.018. Song: b1, iii3 and iii4 no longer extend or fold the wing. |
| Open tau | 4.8 ms real | [D from M] voluntary take-off opens a wing in 10.75-11.5 ms (Card & Dickinson 2008 Table 1) = about 2.3 tau |
| Fold tau | 50 ms real | [E] (unchanged) |
| Bistable hinge, latch margin | 0.1 of activation | [D] one isolated spike gives about 0.08, two spikes within about 4 ms real give 0.11-0.13; b2 is phasic in flight, so an open wing must stay open without it. Kept as specified (coordinator); r16 measures the fraction of stance frames with an open wing; if the closed loop opens wings spuriously, a sustained-b2 criterion is next |
| Engaged | E >= 0.9 while the thorax drive runs | [D]; clutch [M qualitative] Deora, Singh & Sane 2015, PMID 25605915, doi:10.1073/pnas.1412279112 |
| Sine song power gate | full at A = power_on | [E] the former law's form (full at the beat threshold) |
| Wingbeat senses (haltere, wing/tegula CS, notum) | follow an engaged wing (`flying()`) | [D] a thorax beat with both wings disengaged is not sensed; no source measures it. The halteres are mechanically coupled to the thorax (Deora et al. 2015), so haltere input during a folded-wing thorax beat is an open question |

Unit tests (`tests/wing_song_tests.cpp` test_gate, both sexes; fly job host 23 Dec, all checks pass):
1. Folded wings with flight-level A (power MNs 5 Hz brain, A 0.25): the thorax beat runs, no
   stroke, no lift on either wing, E stays 0.
2. A right b2 burst with that A: the right wing alone strokes and makes lift; it engages
   12.0 ms real after the burst starts.
3. Power MNs silent: the beat stops when A falls below OFF (after 4.5 s real), not before
   (it runs on between OFF and ON); afterwards no stroke or lift although the right wing stays
   open. A regular 2.0 Hz real power-MN train does not start the beat; 2.4 Hz does.
4. A stance-like pattern (regular trains: b2 0.7-1.6 Hz real, iii1 11-17 Hz real, b1/b3/i1/i2/iii3
   and the power MNs at the r14 male stance rates): both wings stay folded, no stroke or lift.

Measurements (printed, not checks):
- The lowest regular power-MN rate that starts the beat: 2.12 Hz real (male), 2.14 (female)
  with the rate estimate (1.70 / 1.85 before it); the remaining 2-4 % is the spike drive's
  2 ms sampling of its trace.
- Poisson trains at the same stance rates do open wings: chance b2 doublets (two spikes within
  about 4 ms real) switch the latch (60 s real: stroking in 0.03-6.8 % of frames per wing).
  The networks' own r14 trains (open-loop replay, `target/flyc/scripts/unfold_replay.py`) had
  1-3 b2 spikes per side in 6 s brain and no b2 doublet: no wing would have opened.

Open scale question (not changed here): the spike drive's power scale (u = 1 at 20 Hz, hover
5 Hz) is in brain (model) time, so hover is 14 Hz real against Gordon & Dickinson's 5 Hz; the
steering scale (2 x the hover beat) is likewise in model time. The thresholds above are converted
to model time, so they mean what they say in real Hz. The hover set point goes to real Hz in r17
(coordinator), with the JO fix: it matters only in flight, and r16 is about stance.

## Johnston's organ fix and the hover set point in real Hz (`fly_senses.hpp`, `fly_wings.hpp`; r17, 23 Dec 2026)

r17 = r16 + this section. The coordinator approved items 1-6. Items 2-4 were decided against the measured literature: according to PubMed (sources below), the measurements won on all three.

| Item | Value | Label and source |
|---|---|---|
| 1. Gravity reference | `(g - g_upright) . push`. `g_upright` is the thorax's own down axis in the head frame of the neutral start pose: the world sets it on the first frame from the root's -z, so it holds wherever the fly is placed (floor, wall or ceiling) | [E from M]: C/E sense static deflection by gravity and wind (Kamikouchi et al. 2009 PMID 19279630, doi:10.1038/nature07810; Yorozu et al. 2009 PMID 19279637, doi:10.1038/nature07843). Before r17 the zero was gravity-free: an upright fly sat at -0.73 deg, above zone E's 0.3 deg threshold, and E drove DNg02/DNp15 tonically at rest |
| 2. C/E thresholds | unchanged, 0.3 / 1.5 deg. Gravity across the lever is about 1 deg. Above threshold: the ceiling (1.2 deg), a wall head-down (1.4 deg) and a wall side-on (0.5-0.9 deg). EXCEPTION: head-up on a wall. The funiculus push axis (0.654, 0.191, 0.732) points forward and up, so gravity there changes almost across it (-0.16 deg) and gives only a weak E response, about 26 Hz in the low member | [E], supported by aPN3 (push/pull C/E input) responding to 0.5-8 um steps at the distal branch point, about 0.2 deg (Chang et al. 2016 PMID 27974164, doi:10.1016/j.neuron.2016.09.059). REJECTED alternative: Yorozu's "weak below 0.04 mm" of arista displacement. Over the 170 um lever (165-175 um [M], Azevedo & Wilson 2017 PMID 28943231, doi:10.1016/j.neuron.2017.09.004; about 148 um [E] from Lehnert et al. 2013 PMID 23312520, doi:10.1016/j.neuron.2012.11.030) that is 13 deg (7-15 deg). It is a calcium-imaging readout with an unknown contact point |
| 3. A/B sensitivity (particle velocity at the best frequency) | two members (range fractionation). Population half-maximum 1 mm/s; 90 % at 3 mm/s; the low member responds (5 % of its maximum) at 0.06 mm/s. Hill n 1.2 (low) and 3 (high); member half-maxima 0.698 and 1.155 mm/s, fitted to those three points. Was 0.5 / 1.5 mm/s at n 3, so 10 % at 0.24 mm/s | Half-maximum [M]: the A/B generator current is half-maximal at 1e-3 m/s at 100 Hz (Lehnert 2013, as given by Azevedo & Wilson 2017). Saturation [E]: A/B calcium responses saturate within the 0.25-2 mm/s tested (Clemens et al. 2018 PMID 29317624, doi:10.1038/s41467-017-02453-9). Threshold [M]: 5.7e-5 m/s at 300 Hz was "the lowest intensity that elicited a response" (Lehnert 2013); taking 5 % as "a response" is [E]. Shallow low member [E]: Patella & Wilson 2018's most sensitive type gave a 2-fold response to an 8-fold amplitude (PMID 29657118, doi:10.1016/j.cub.2018.02.074). Yorozu's 11 mm/s "maximally activated" A/B in a frequency-tuning figure; it is not a measured saturation. Sensitivity: `NM_FLY_JO_SAT_MM_S` 1 and 11 (every half-maximum scales by SAT / 3) |
| 4. A/B phasic adaptation | a state follows each member's response with tau 20 ms and takes 0.5 of it away: a sustained tone settles at half its onset response. Primed at rest (no start-up burst) | Tau [E from M]: CAP intensity adaptation "on the order of 5-20 ms", recovery within about 30 ms, neural not mechanical (Clemens 2018); the transducer regains sensitivity "within 27 ms" (Lehnert 2013). Fraction [E from M]: the antennal-nerve sound-evoked potential falls from onset to steady state, to 0.51-0.56 of the onset at 200 Hz, 90-98 dB, and 0.27-0.70 over 100-400 Hz (Pézier & Blagburn 2013 Tables 1-2, PMID 23940751, doi:10.1371/journal.pone.0071419); range 0.3-0.75. This SUPERSEDES the 50-200 ms window approved earlier, which matched calcium-indicator kinetics (Yorozu imaged at 6.1 frames/s), not JON adaptation. Clemens' adaptation is divisive (the steady state is nearly intensity-invariant); the subtractive form on the saturating drive is the simpler approximation [E], exact at one operating level. Sensitivity: `NM_FLY_JO_ADAPT_TAU_MS` 5 and 50 |
| 5. Own-wingbeat vibration | only while the fly's own wings stroke: `in.beating` follows `FlyWings::flying()`, which since r16 means a wing engaged on a beating thorax. 2.5 mm/s at full power on the new scale, the r16 drive | [M] in flight, JO follows the wingbeat (Mamiya & Dickinson 2015 J Neurosci 35:7977, PMID 25995481, doi:10.1523/JNEUROSCI.0034-15.2015); magnitude [E], unchanged |
| 6. Check | if sound alone through JO-A/B still drives DNp01 above threshold, it is reported, and no connectome weight is changed | [M] sound alone is subthreshold for the giant fibre (Pezier et al. 2014 PMID 25164665, doi:10.1523/JNEUROSCI.1939-14.2014) |
| Zone D | the r16 scale (0.4 per mm/s); its tuning and sensitivity are unknown | [E], unchanged |
| Spontaneous JO activity | none | DOCUMENTED GAP: no source gives per-neuron spontaneous JO rates |
| Hover set point | 5 Hz REAL power-MN rate, `u = 5 / (20 x sqrt 8) = 0.088` (was `u = 0.25`, 5 Hz brain = 14 Hz real). `power_ratio()` applies Gordon & Dickinson's linear relation to the real rate | [M] G&D 2006 measured in real MN rates (3 -> 9 Hz = 1.7x power, PMID 16537527, doi:10.1073/pnas.0510109103); DLMs fire 4.25 +- 0.9 Hz in sustained tethered flight (Iyengar & Wu 2014 PMID 25159538, doi:10.3109/01677063.2014.957827). This closes the open scale question of the r16 section. The steering scale (2 x the hover beat) is unchanged |

Tests: `tests/jo_tests.cpp` (standalone) covers:
- an upright fly at rest drives neither C nor E, while the gravity-free zero did;
- the ceiling, a wall head-down and a wall side-on are above the C/E threshold; head-up on a wall is weak (printed);
- A/B onset sensitivity at 0.06, 1 and 3 mm/s;
- the steady state at half the onset, the 1/e decay at tau, and recovery in silence;
- no own-beat drive while no wing strokes.

## prod60 start placement (23 Dec 2026)

The 60 s production run (prod60) starts the two flies from a new placement. Everything else is r17 central's.
The placement is environment: it suggests an encounter and forces nothing. The brains still decide what the flies do.

Old placement (r14-r17, `closed_loop.sh`'s default, kept as the default): `--placement 0 0 0 -0.0215 0.002 0`.
- The male started 2.70 mm real behind the female, both heading 0 deg.
- She saw him at +175 deg, inside her rear blind spot of about 30 deg. In r16 her eyes logged 0 frames seeing the other fly. He saw her in every frame.
- The flies started 0.03 mm apart.
- Her left fore pad started on the sugar drop.

New placement (`PLACEMENT="-0.015 0.014124 0 -0.001 -0.010124 1.047198"`, model m and rad):
- The pair is centred on the chamber centre (-0.008, 0.002), at 1.75 mm real either side of it.
- Female: offset (-0.88, +1.52) mm real, heading 0 deg. Male: offset (+0.88, -1.52) mm real, heading 60 deg.
- Their paths cross about 3.5 mm ahead of each fly, 1.2 mm from the sugar drop.
- Measured at the set-down with `target/flyc/scripts/placement_check.py` (MuJoCo `mj_forward`, real mm):

| | female | male |
|---|---|---|
| thorax to thorax | 3.50 | 3.50 |
| the other fly's bearing from the head axis | -60 deg (front-right) | +60 deg (front-left) |
| nearest chamber wall | 2.04 (hind pad) | 2.31 |
| under the lid | 2.84 | 3.04 |
| nearest part of the other fly | 1.04 (fore pads) | 1.04 |
| sugar drop | 1.40 | 1.29 |

- At the set-down, the only contacts are the 12 tarsal pads on the table.

Why this placement:
- The owner's spec is a male and a female interacting, and in r16 nothing happened between them.
- The separation, 3-4 mm, and each fly inside the other's visual field (|bearing| < 165 deg) were the coordinator's brief.
- Offsetting the flies diagonally, with their headings crossing, keeps each fly out of the other's path at the start.
- The 5-body-length clearance of the test-B tip-over rig does not apply. The chamber is 12 mm across and 4.5 mm high inside, the standard courtship assay size. Its centre is only 2.4 body lengths from the wall, so the pair is centred instead.
- A 1 s settle check precedes prod60, with the r17 central settings and this placement (`target/flyc/scripts/job_settle_r17.sh`, `settle_check.py`). It checks for no tip-over, no contact between the flies and both flies' eyes seeing the other.

RNG and reproducibility (audited 23 Dec):
- Every draw on the closed-loop path comes from fastrand's thread-local generator on the stepping thread. The runner seeds that generator from its own `rng` when each step's kernel starts, and writes it back when the kernel ends, so a per-frame thread takes the runner's stream.
- No draw sits inside a rayon parallel block.
- The import seeds the runner's `rng` from the snapshot's `rng_seed`, or from a fixed constant when the snapshot has none, never from entropy. Both nets_v9_bind snapshots carry `"rng_seed":7`.
- The brain-pane replays drifted from the closed loop after 4.014 s. The cause was the replay's row time, `4.014 x 1000 = 4014.0000000000005` ms, which skipped that row. It was fixed in `src/ui.rs` `replay_row_ms` (77f700c0) before the r16 UI build.

## r18: one campaniform field per afferent, 26 hair plates, citation fixes, time-base audit (23 Dec 2026)

r18 = r17 + this section. It runs after prod60's UI captures and before the r17 sensitivity
variants (coordinator, 23 Dec). The world's behaviour is r17's. The changes are in the import
(`nets_v10_r18`, a new directory) and in comments.

Why: the prod60 roll analysis found the depressor MNs nearly silent while the levators fire
5-13 Hz real (female hind depressors 0-0.9 Hz). The net CTr muscle torque is about 0.5 % of the
rating, and the hind legs carry 64 % (female) and 81 % (male) of the load. No sign error was found:
every CTr pitch unit turns the joint the way its BANC or MANC muscle annotation names, on all 12
legs (`target/flyc/scripts/ctr_units_summary.py`).

| Item | Change | Label and source |
|---|---|---|
| Sparse campaniform pools | A leg CS pool with fewer afferents than fields gives each afferent one whole field (both of its threshold channels at 1/2), trochanteral first: trd, then trv. Before r18, the pool's 2 afferents were dealt round-robin over the 10 channels, so each one carried all five fields at 1/5. This affects the mid and hind legs (2 SNpp53 each in BANC v888 and the male CNS v1.0) and the male rf leg (2). Importer: `channels.one_field_pools = ["cs_"]`, `field_priority = ["_trd", "_trv"]`, `bio.rs deal_pool` | [M] in stick insects, forces on the trochanteral receptors give positive feedback to the depressor in all legs (Zill et al. 2018 J Neurophysiol 120:1807-1823, PMID 30020837, doi:10.1152/jn.00371.2018). DOCUMENTED CHOICE: the lower BANC or body id takes the dorsal field, because the connectomes do not annotate fields. DATA GAP: the femoral, tibial and tarsal fields of these legs keep no afferent (report `channel_fields_without_an_afferent`) |
| Hair plates | 26 BANC orphan hair plates (annotated `joint_angle`) bound by `binding/afferent_bindings_banc_r18.import.csv` (the 63 r16 bindings + 26). Front legs: all 13 go to the trochanter pool (`hp_*f_tr_flex`). Mid and hind legs: one pool per leg, so 13 go there | Floor: the SNta rule (`roll_bindgap_loo.py`, hair-plate floor 0.25); every one of the 26 is at or above it, and its connectivity pick equals its annotation. Front coxa or trochanter by connectivity: leave-one-out over the 52 bound front hair plates was 100 % right at every margin, and the 13 orphans pick trochanter with margins 0.19-0.55 (`roll_hp_split.py`, `preview/roll_diag/roll_hp_split.json`). No other proprioceptive orphan is bound (coordinator: not on annotation alone) |
| CS-like orphans | none bound. 39 orphans' outputs best match a CS pool: 32 on the front legs (most are hair-plate-annotated SNpp45/52) and 7 on the mid and hind legs (two rh SNta21 pick the opposite side's pool) | `preview/roll_diag/roll_bindgap_loo.json` candidate_detail. DATA GAP: BANC v888 has almost no mid/hind CS candidates |
| Citations | Mamiya et al. 2018 Neuron 100:636-650, PMID 30293823, doi:10.1016/j.neuron.2018.09.009 (it was "Neuron 100:1" in `fly_senses.hpp`). The contract's "Mamiya et al. 2018 Nat Neurosci 21:1324" entry, which is not on PubMed, is removed. Dinges et al. 2021 J Comp Neurol 529:905-925, PMID 32678470, doi:10.1002/cne.24987 (it was doi:10.1002/cne.25092). Mamiya et al. 2023 PMID 37562405 | verified on PubMed |

Time-base audit (coordinator: every `*_hz` or tau constant in `fly_mn_rate_drive.hpp`, `fly_senses.hpp` and `fly_wings.hpp` checked for a model-against-real slip):

| Constant | Clock | Intended basis | Finding |
|---|---|---|---|
| Leg, proboscis and other MN full rate, 100 Hz (`fly_mn_rate_drive.hpp`) | model (brain) | the comment called it a fused tetanus, an estimate | NOT A SLIP. With the muscle's activation kinetics, the 10 ms model trace reproduces Azevedo et al. 2020's measured tibia-flexor twitches (eLife 9:e56754, PMID 32490810, doi:10.7554/eLife.56754): fti_cal gives 12.2 / 1.07 / 0.009 uN for one spike of a fast / intermediate / slow MN against about 10 / 1 / <0.1 uN, and two spikes give 1.65x one against about 1.6x. A 100 Hz REAL scale (35.4 Hz model) gave 23.1 / 2.02 / 0.023 uN and 1.48x, and was not adopted (`target/flyc/feet/fti_cal_r18` on the fly job host). Only the comment changes: twitches fuse at about 130-200 Hz real |
| Wing steering and tension full rate, 2 x the hover beat | model | one spike per wingbeat (real Hz) gives hover activation 0.5 | FOUND, NOT APPLIED. By its label it is in the wrong clock: one spike per model wingbeat gives 0.18. Changing it would also change `kLatchMargin` (0.1, [D]: one isolated twitch, about 0.08, must never switch the latch). With the label's scale, one b2 spike peaks at about 0.15 and two spikes in successive frames at about 0.25-0.28. Before r19 it is tested against measured steering-muscle twitch and summation data, fti_cal-style. It counts as a slip only if the current value misses the measurement. If it changes, the margin is re-derived by its own rule in the same change |
| Power MN full rate 20 Hz, on/off 2.2 / 1.2 Hz, hover 5 Hz, rate window 200 ms (`fly_wings.hpp`) | model scale, thresholds and hover converted from real (r17) | real (G&D 2006, Iyengar & Wu 2014) | no slip (r17) |
| Wing open/fold tau 4.8 / 50 ms, twitch rise/decay 1 / 4 ms, song and pulse resonances, thorax phase (`fly_wings.hpp`) | real, converted with `time_stretch()` | real | no slip |
| Afferent rates (`r_max`, `r_spont`), adaptation taus, onset timers, photoreceptor clock, renewal dead time (`fly_senses.hpp`) | real: integrated over `real_seconds(dt)` | real | no slip. The CS damping term converts the real qdot to model units on purpose |

Also flagged, unchanged: the front and hind CTr depressor capacity is in uncalibrated musculoskeletal
units (female full isometric 7.6 / 10.5 uN mm, against 152 on the TTM-calibrated middle legs; the
TTM is the jump muscle). DATA GAP: no T1/T3 trochanter depressor force was found. No standing
depressor or levator rates were found for Drosophila either. Azevedo 2020 records slow tibia
flexors at about 30 Hz tonic in a glued fly, with fast and intermediate units silent.

Checks (`target/flyc/scripts/job_r18_*.sh`): the importer's `bio::` unit tests, including
`deal_pool_gives_one_field_per_afferent_when_afferents_are_short`, and its fixture test; the
r17 world test set; `cs_feed_check.py` (no sparse-pool afferent carries two fields, and trd and
trv are fed); then r17's acceptance metrics (`job_metrics.sh`). The coordinator's r18 metrics,
against r17 central (`r18_summary.py`):
- depressor and levator MN rates per leg;
- net CTr torque;
- load share per leg;
- each pad's attached fraction and holding force;
- campaniform afferent rates per field;
- roll drift rate over 6 s.
Nothing here forces depressor tone. The question is whether it appears.

## r18b: bilateral flight engagement; a lone open wing takes the song envelope (`fly_wings.hpp`, R1, 23 Dec 2026)

r18b = r18 + this section. Only the world binary changes (`fly_pair_world_r18b`); the import
(`nets_v10_r18`) and the brains are r18's.

Why: prod60 tipped at 8.47 s. The female's thorax had been beating since 1.69 s (power-MN
activation 0.10, about 5.8 Hz real, from the brain's own power MNs). At 7.85 s two left b2 spikes
(frames 3920 and 3924) and one left b1 spike opened the left wing alone (latch open at frame
3927). From frame 3942 the left wing stroked at near-hover amplitude by itself, which rolled the
fly from -25.6 deg through 0 to +88 deg in 0.7 s while the legs and pads resisted. Before r18b a
wing stroked when the thorax beat and ITS OWN unfold state was engaged (a per-wing clutch, r16),
so one open wing on a beating thorax produced a full flight stroke on one side.

| Item | Change | Label and source |
|---|---|---|
| Flight engagement | `stroking(side)` = thorax beating AND both wings' unfold state >= `kEngagedExtension` (0.9). Both or neither wing strokes. `flying()` follows, and with it the haltere, wing, tegula and Johnston's organ senses and the aerodynamics | [D from M]. At flight onset the CNS "synchronously engage[s] hinges of the left and right wings", and the circuit needed for that bilateral engagement does not control the unilateral wing extension of courtship (Sadaf et al. 2015 Curr Biol 25:80-86, PMID 25496964, doi:10.1016/j.cub.2014.10.069). Song and flight are exclusive and the flight command overrides the song command (O'Sullivan et al. 2018 Curr Biol 28:2705-2717, PMID 30146152, doi:10.1016/j.cub.2018.06.038). The IFMs fire tonically during song (Coen et al. 2016 Neuron 89:629-644, PMID 26844835, doi:10.1016/j.neuron.2015.12.035) |
| Lone open wing | an open wing outside the bilateral engagement (other wing folded, or thorax below the flight drive) takes `song_envelope()`, not `flight_envelope()`. It makes no lift | same sources. The song envelope's amplitude and resonances are r16's, unchanged |
| Tests | `wing_song_tests`: test_sine gains a lone-wing phase (flight-level power with only the right wing open: thorax beats, `flying()` stays off, neither wing takes the flight stroke, the open wing keeps the sine song) and a both-wings phase (a left b2 burst opens the left wing: both take the flight envelope from the same frame). test_gate step 2 becomes gate 2 (right b2 only: no stroke, no lift) and gate 2b (left b2 burst: both stroke from the same frame, lift on both sides, engaged within 20 ms real of the second burst). test_flight_unchanged already opens both wings and is unchanged | `tests/wing_song_tests.cpp` |

Flagged, not used: Chakravorty et al. 2014 (PLoS One 9:e90077, PMID 24587213,
doi:10.1371/journal.pone.0090077) states that males "beat only one wing at a time during singing
... at an amplitude that is 1/4th of that during normal flight", citing its reference [18]. That
reference was not resolved, so the 1/4 ratio is UNRESOLVED and is not used. R1 does not depend on
it. R1' (scaling a lone wing's stroke to 1/4 of flight) was REJECTED by the coordinator.

Also decided with R1 (coordinator, 23 Dec):
- R2: no change.
- R4, for r19: the opener burst that switches the latch is modelled on the real b2 doublet of
  about 10 ms real (Lehmann and Gotz 1996 J Comp Physiol A 179:311-322, PMID 8785006, doi:10.1007/BF00194985:
  b2 spikes within a burst at about 100 Hz, one per two wingbeats). The rule that a wing can open at rest is [D]. It goes in with the steering time-base
  change and the re-derived `kLatchMargin` (one spike, about 0.15, must never switch the latch;
  two spikes in successive frames, about 0.25-0.28, must).
- R3, later brain-side work, read-only first: the GABAergic synapses onto the DLM and DVM MNs and
  the flight CPG in both imports, with their sign and strength in the runner, and whether the
  octopamine and tyramine state is represented. Nothing is suppressed. Picrotoxin raises DLM
  firing to 10-20 Hz with the wings up (Lee, Iyengar and Wu 2019, PMID 30982417,
  doi:10.1080/01677063.2019.1581188), against sparse firing at rest (Iyengar and Wu 2021,
  PMID 34278939, doi:10.1080/01677063.2021.1950714).

## Fix 1 of the roll diagnosis: FeCO hook velocity thresholds from the literature (`fly_senses.hpp`, 24 Dec 2026)

Coordinator 24 Dec (approved mapping). The hook afferents' velocity threshold (the half-activation
of the Hill law, n 3) moves from 100 / 600 deg/s (channels _0 / _1, no source) to the values of the
hook models in Dallmann et al. 2025 (According to PubMed: Nature 647:445-453, PMID 40963018,
doi:10.1038/s41586-025-09554-2), Methods, "Computational models for predicting calcium signals in
neurons": "For hook flexion neurons, we used a threshold of -5 deg/s for the dataset from ref. 21
and -50 deg/s for our dataset. We chose a different threshold for our dataset to account for a
higher amount of tracking noise." Hook extension neurons were not tested in ref. 21; the paper
models them at +50 deg/s from its ref. 22. Extended Data Fig. 2h: above -50 deg/s the model
predicts the strong responses to slow flexions seen in the measured calcium signals (hook flexion
axons, N = 14 flies, Extended Data Fig. 2d-e).

- Flexion 5 deg/s, extension 50 deg/s (real), identical on every leg and in both flies.
- These are step thresholds chosen for a calcium model, not measured afferent thresholds. Open: the
  extension value may carry the same tracking-noise allowance, so the true threshold could be lower.
  Not tuned to pass a test.
- Both channels (_0, _1) take the same value. This is not purely a threshold change: at slow speeds
  both channels now fire where neither did, about twice one channel's low-velocity drive. The
  channel count is a model discretisation; if a source for range fractionation of hook velocity
  tuning turns up (to check: Mamiya et al. 2023 Neuron, doi:10.1016/j.neuron.2023.07.009), restore
  it from that source.
- Unchanged: Hill n 3, 200 Hz maximum, adaptation tau 50 ms; the claw and club laws.

## Fix 2 of the roll diagnosis: FeCO claw mid-range silence (`fly_senses.hpp`, 24 Dec 2026)

Coordinator 24 Dec: a correctness fix in its own right, stacked on fix 1 (test tag hk1cl2). Claw
position tuning becomes flexion- and extension-selective with no claw active near 90 deg. According
to PubMed, Mamiya et al. 2018 (Neuron 100:636-650, PMID 30293823, doi:10.1016/j.neuron.2018.09.009),
Results, "Claw neurons encode tibia position ...", Figure 5A (n = 10 flies): extension-tuned claw
axons active between 90 and 180 deg, flexion-tuned between ~90 and 18 deg; "Neither group was active
in the middle of the joint range, close to 90°." Figure 7F-H (n = 5 cells from 5 flies): "Each cell
responded to either flexion or extension, but not both"; single cells peak at different angles
(range fractionation). 90 deg is the same angle in their convention (180 = extended) and in ours
(flexion from straight).

- Set points: each direction tiles its own half of the joint range, from 90 deg to the joint limit
  (flexion 90-143, extension 27-90 deg), by the existing rule (set point k at (k + 1) / (n + 1) of the
  half, slope width half the spacing). n 4: flexion set points 100.7 / 111.3 / 122.0 / 132.7 deg,
  slope width 5.3 deg; extension 77.5 / 65.0 / 52.5 / 40.0 deg, 6.3 deg. Was: both directions over
  the whole 27-143 deg range (50.2 ... 119.8 deg, width 11.6 deg).
- At 90 deg: the most sensitive channel of each direction at sigmoid(-2) of 120 Hz (14 Hz), the
  others under 2 Hz; was about 264 Hz summed over the 4 set points of each direction.
- Side effect, inherent in the halved range: the per-afferent slope at a set point doubles (about
  5.7 / 4.8 Hz/deg flexion / extension, was 2.6), and each direction's population covers 0-120 Hz
  per afferent over half the angle.
- Identical on every leg (all six FTi ranges are 27-143 deg) and in both flies. Unchanged: 120 Hz,
  the sigmoid law, the hook law of fix 1, the club law.
- Open: the population minimum is "close to 90°" (Mamiya 2018); Dallmann et al. 2025 fit the claw
  population as U-shaped around ~80 deg. 90 is used, as the primary measurement.

## BANC label gaps (`fly_body.hpp`, `fly_ltm_units.hpp`, `fly_pair_world.cpp`; 24 Dec 2026)

Coordinator 24 Dec, after the static L/R audit of the roll diagnosis. One rule, both flies: leg MN
complements are bilaterally symmetric, so a class or muscle with MNs on one side of a leg pair and
none on the other is a label gap, not a biological absence; and BANC, the female's own connectome,
wins over MANC (the male VNC) in the female's typing. The audit (target/flyc/tools/pool_audit.cpp:
the world's own FlyMotorMap + LTM classes + FlyLegMuscles on the nets_v13_enc labels) found three
female interface asymmetries, each a gap or conflict in the BANC table that the code turned into a
per-side force difference, and one derived gap in the male (the LTM size-rank classes).

**What.**
- `kLabelGapFixes` (28 rows) relabels BANC MNs from homology evidence or BANC's own typing (scripts
  in target/flyc: banc_label_gaps.py on a verified archive copy of BANC v888, meta + edge
  list v3; Bates et al. 2026 Nature, doi:10.1038/s41586-026-10735-w). `resolve_mn_output` applies a
  row before resolving the MN and flags it `LABEL_GAP_FIX`. The network labels are unchanged: only
  the body mapping of these MNs changes.
  1. rm tibia flexor 720575941573687049 -> tibia_flexor_Fast. BANC types one Fast flexor on lf, lm,
     lh, rf and rh and none on rm, and `share_pools` passed the missing fast class's share (0.697) to
     rm's intermediates: at tonic drive the rm flexor was 3.8x the lm flexor. The fast flexor is the
     largest MN of the pool (size principle, Azevedo et al. 2020, doi:10.7554/eLife.56754; input
     synapses track MN size, Lesser et al. 2024, doi:10.1038/s41586-024-07600-z). In BANC the Fast
     MN has the longest cable and most inputs in 4 of the 5 typed legs (rf second); in rm this MN is
     the largest on every measure by a wide margin (cable 5,496 vs 4,453 um, inputs 7,381 vs 5,094,
     volume 43 vs 23 um3). Input profiles by presynaptic type do not separate fast from
     intermediate flexors (lm: cosine 0.79-0.96), so they are not used. Confidence moderate (size
     rule); its MANC type reads "Acc. ti flexor MN" (maleCNS "Ti flexor MN").
  2. rm 720575941644474312 (MANC MNml29) -> pleural remotor and abductor. BANC types it
     sternal_adductor_MesoLN_dorsal_5 and its lm homolog (MNml29, input-profile cosine 0.958)
     pleural_remotor_and_abductor_MesoLN_dorsal_5; the male CNS has MNml29 in the remotor pool on
     both middle legs beside a separate "Sternal adductor MN". Before, lm had no sternal adductor
     and calibrate_thc gave lm's two anterior rotator MNs x114 against x23 on rm. Now neither female
     middle leg has a sternal adductor MN, and both get x114 (open data question below).
  3. BANC wins over the importer's MANC bilateral consensus: 26 MNs, 8 keys (fly_motor.rs
     `MancRule::Consensus` had sent each to its MANC type's target because the same disagreement
     is found on both sides). Each takes its BANC target with the DOFs, unit and action of the other
     MNs of that target on its leg (rows generated from nets_v13_enc/banc_tables/
     mn_target_conflicts.csv, rule bilateral_consensus):

     | neuromere | BANC type (target kept) | MANC type (target the consensus chose) | MNs L / R |
     |---|---|---|---|
     | T1 | tarsus_depressor_A / _B (tarsus depressor) | Acc. ti flexor MN (accessory tibia flexor) | 1 / 2 |
     | T1 | tarsus_depressor_B, _retro_tarsus_depressor (tarsus depressor) | Ta levator MN (tarsus levator) | 1 / 1 |
     | T2 | femur_reductor (femur reductor) | Pleural remotor/abductor MN (pleural remotor and abductor) | 2 / 4 |
     | T2 | sternotrochanter_extensor_MesoLN_dorsal_3 (sternotrochanter extensor) | Tergotr. MN (tergotrochanter extensor) | 1 / 1 |
     | T3 | accessory_tibia_flexor_B (accessory tibia flexor) | ltm MN (long tendon muscle) | 1 / 2 |
     | T3 | accessory_tibia_flexor_B / _C (accessory tibia flexor) | Ti extensor MN (tibia extensor) | 2 / 1 |
     | T3 | femur_reductor, _dorsomedial_ribbon (femur reductor) | Pleural remotor/abductor MN (pleural remotor and abductor) | 3 / 2 |
     | T3 | trochanter_extensor_LinJ / _MetaLN (trochanter extensor) | Sternotrochanter MN (sternotrochanter extensor) | 1 / 1 |

     The T3 tibia extensor rows are the lh / rh extensor pool asymmetry the audit found (lh 4
     extensor MNs, rh 3; non-fast extensor share 0.25 vs 0.18). Counts after (L / R): hind tibia
     extensor 2 / 2; middle femur reductor 6 / 6 and remotor 1 / 1 (was 4 / 2 and 3 / 4); hind femur
     reductor 5 / 5 and remotor 1 / 1 (was 2 / 3 and 4 / 3).
- `share_pools`: a flexor class with no MN on a leg passes its share to another class only when it
  is absent on both legs of the pair (the male CNS has no fast annotation anywhere). A class present
  on the contralateral leg only is a label gap: its share is not moved (the gap must be fixed in
  the labels).
- `fly_ltm_units.hpp` `class_counts_paired`: an LTM pool lacking a size-rank class its contralateral
  pool has takes the contralateral count of that class from its slowest classes. Male rf (7 LTM MNs,
  lf 8) was 5/2/0 slow/intermediate/fast against lf 5/2/1; now 4/2/1. No female leg changes.
- `FlyMotorMap::side_gaps()` lists every (leg pair, peripheral target, motor-unit class) with MNs on
  one side only, after the LTM classes are assigned; `label_gap_fixes()` counts the relabelled MNs.
  The world logs both at set-up ("label-gap fixes applied", "LABEL GAP"), for both flies;
  pool_audit fails (exit 1) on any gap.

**Result (pool_audit, nets_v13_enc).** Female: 28 fixes, 0 gaps; male: 0 fixes, 0 gaps. PASS for
both. No muscle-unit, direct-unit, torque-limit or calibration asymmetry above 2 % in either fly.

**Open.**
- Data question for the owner: both female middle legs now carry their ThC protraction target on
  two sternal anterior rotator MNs at x114 (the male x23 with a sternal adductor MN). A real middle
  leg has a sternal adductor muscle, so "no middle-leg adductor MN in BANC" is most likely a typing
  gap. Side by side: the maleCNS-NBLAST homologs of the male's middle "Sternal adductor MN" are lm
  720575941537008370 (BANC accessory_trochanter_flexor, MANC "Sternal adductor MN", maleCNS
  "Sternal adductor MN", 745 input synapses; male lm adductor 874) and rm 720575941459438224 (BANC
  accessory_trochanter_flexor, MANC "Acc. tr flexor MN", maleCNS "Sternal adductor MN", 943; male
  rm 2,342). BANC typing wins, so they stay accessory trochanter flexors.
- The importer itself does not check for gaps yet (a follow-up: the same side-gap list in the
  import report).

## FeCO afferent kind label gaps (`fly_senses.hpp`, `fly_pair_world.cpp`; 24 Dec 2026)

The input side of the BANC label-gap rule. The female's FeCO afferents take their kind (claw /
hook / club) from BANC `cell_sub_class`; an unspecified leg chordotonal afferent is imported on a
TiTa CO channel. `kAfferentRelabels` (10 rows) moves an afferent to another FeCO channel only on
homology evidence that is not seeded by the label under test:
- kind: its output profile by postsynaptic cell type (side removed) against the MIRROR leg's kind
  centroids is nearest the new kind by a cosine margin >= 0.4, and a label-free k-means (k 3) of
  its own leg's identity-level profiles puts it in a cluster of that kind. The threshold comes from
  the front legs, whose kind counts are symmetric: at 0.4, 0 of 109 (lf) and 1 of 96 (rf) labelled
  afferents disagree with their label (the rf one, a hook read as a claw, is row 6: the rule is the
  same on every leg).
- direction (flexion / extension, claws and hooks): the nearer of the mirror leg's direction
  centroids (every row's margin >= 0.38); set point: the least occupied of the new field's
  channels (ties: the lowest), as the importer's id-order deal balances them.
- rows: lf 1 and rf 4 unspecified -> club; rf 1 hook -> claw; lh 1 claw -> hook; rh 1 unspecified
  and 2 hooks -> claw (all flexion). Claws after: 27 / 26, 34 / 13, 37 / 28.
- No neuron is added or dropped; the input index keeps its afferent and only the encoder it hears
  changes (`heard_base`). The world logs "FeCO afferent relabels applied: N of 10" (female; male 0).
Evidence: target/flyc/scripts/feco_homology.py, feco_relabel_plan.py; preview/label_gaps/
feco_homology_m0.4.json, feco_relabel_plan_m0.4.{json,txt} (git-ignored analysis outputs).

The middle-leg claw deficit (lm 34 / rm 13) is not a label gap (rm's afferents do not resemble lm's
claws); it is reconstruction incompleteness (unrooted claw-like arbors in BANC), handled by the
FeCO completeness compensation in the nets (target/flyc/nets_v14_feco, feco_compensation.json),
not here.

## v21 part 1: a CTr depression-limit hair-plate channel, `hp_<leg>_tr_ext` (`fly_senses.hpp`, `fly_sense_tables.hpp`; 26 Dec 2026)

**Why.** Every trochanteral hair-plate afferent sat on `hp_<leg>_tr_flex`, a levation-limit
detector. In the female (BANC) the front-leg trochanteral plate cells excite the levator
directly (nets_v20b_label, structural hp_tr_flex -> tr_lev e1+e2+e3 +0.521 x1e3, mean of legs,
e1 +0.627; positive on all 6 legs). A levation
limit that excites levation is a positive-feedback fold loop, consistent with the left legs
folding in the roll diagnosis (D2). Pratt et al. 2026 (Nat Commun,
doi:10.1038/s41467-026-69333-z) find that each Drosophila hair plate's reflex is matched to the
joint limit it detects and drives the leg away from it. A cell that drives levation therefore
detects the opposite (depression) limit, and the world had no channel for it.

**What.**
- `docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv`: six rows
  `hp_<leg>_tr_ext` (`dros_s_hp_<leg>_tr_ext_{0..1}`), appended after the 326 existing rows, so
  every existing group keeps its index. Each is its leg's `hp_<leg>_tr_flex` row with the
  response, count note, confidence ("estimated ...") and source changed.
- The 18 leg hair-plate rows: the confidence string no longer claims a published "TrHP5
  flexion" limit. Pratt 2026 does not publish one. It now reads "the CxHP8 promotion limit is
  published, Pratt 2026; the remotion and trochanter groups are estimated".
- `fly_sense_tables.hpp`: the `kSenseGroups` block is re-emitted from that CSV exactly as
  `scripts/gen_fly_body_tables.py` (at `SE_COMMIT`) writes it, giving 332 groups and 4850
  channels. The emulation reproduced the d6 header byte for byte from the d6 CSV before the
  edit. The rest of the header is unchanged.
- `fly_senses.hpp` `classify`: `hp_<leg>_tr_ext` sits on the leg's CTr pitch with sign +1 (CTr
  extension = femur depression). Its two set points (0.6 and 0.85 of the neutral-to-max span),
  sigmoid width (0.05) and r_max (150 Hz) are the same as tr_flex. Only the direction is new.
  `tr_flex` is unchanged.
- No net carries a tr_ext label before v21. The v21 nets (label only, from nets_v20b_label)
  put hair-plate cells on it by the reflex-matched-limit rule, labelled "inferred (reflex
  matched to limit, Pratt 2026)". The rule is pre-registered in
  target/flyc/preview/v21_build/PREREG.txt. It was validated blind on the 20 BANC cells with a
  peripheral plate name (16 CoHP8 -> cx_pro, 4 CoHP4 -> cx_rem): 20 of 20 correct.
  target/flyc/scripts/hp_reflex_assign.py.
- A future import with this CSV deals hair-plate pools over four fields per leg instead of
  three.

**Checks.** `tests/hp_tr_ext_tests.cpp` (standalone) covers:
- the table: 332 groups, the tr_ext groups appended, the d6 indices unchanged, no TrHP5 claim;
- resolution: CTr pitch of the own leg, sign +1 / -1, set points, rate;
- transduction over the whole CTr range against the sigmoid on each direction's own span:
  silent at neutral, tr_ext rising with depression and tr_flex with levation, other legs still.

The world binary is the d6 world source (`target/flyc/tools/fly_pair_world_d6.cpp`) built
with these headers. The unchanged sources rebuilt to the d6 binary's md5 (9fea357ca040) first.

## Owner item 2: slow-unit excitation-contraction coupling (`fly_muscles.hpp`, `fly_pair_world.cpp`; 29 Dec 2026)

**Why.** The slow leg units used the same first-order activation as the fast and intermediate units. Their twitch
summation was about 1.7x, and the front tibia flexor's slow pool gave 0.20-0.22 uN at the tip at 30 Hz.
Azevedo et al. 2020 (eLife, doi:10.7554/eLife.56754) record the slow tibia flexor MNs at about 30 Hz at rest
and measure at least 1.5 uN when they are silenced, so the implied summation is about 9x.

**What.**
- The slow-class leg units (kinetics slow, effector leg_muscle) can use the Wilson non-linear muscle model
  fitted to locust slow extensor (SETi) muscle. The source is Harischandra et al. 2019 (PLoS Comput Biol,
  doi:10.1371/journal.pcbi.1007437, Eq 7-10), animal D in Table 2: tau_c 0.152 s, tau_1 0.005 s, tau_2 0.103 s,
  k 1.57, A 25.59 /s, m 1.59 (fit error 0.040).
  - Each MN spike increments the unit's calcium-like state.
  - Force follows the model. Activation is F / F(50 Hz), clamped to [0, 1].
  - Real time is the model time divided by time_stretch, so the kinetics stay the real animal's.
- Drosophila has no published fit of its own, so the locust slow-muscle fit is the nearest one.
- Selection: `NM_FLY_SLOW_EC=wilson`. Unset or any other value keeps the linear path byte for byte, so
  fast and intermediate units never change.
- `fly_pair_world.cpp`: each MN spike also goes to `legs.spike(o)`. It is ignored unless the output is a
  slow unit with Wilson coupling on.

**Checks.** `tests/slow_ec_tests.cpp` (standalone, 0 failures):
- twitch time to peak 48.2 ms (locust 67 +/- 9) and half relaxation 67.7 ms;
- force-frequency over 50 Hz at 10 / 15 / 20 / 30 Hz: 0.278 / 0.487 / 0.645 / 0.838 (data 0.23 / 0.49 /
  0.62 / 0.80); tetanus / twitch at 30 Hz 12.0;
- front tibia slow pool at 29.5 Hz real: 4.92 uN (regular) and 4.53 uN (Poisson), against at least 1.5;
  still rising at 500 ms, as Azevedo report;
- the env switch leaves the linear path unchanged.

## The importer keeps BANC's muscle where MANC disagrees on both sides (`crates/aarnn-connectome-import`, 30 Dec 2026)

**Why.** Since 24 Dec, `fly_body.hpp` `kLabelGapFixes` row 3 gives the 26 MNs of the importer's
MANC bilateral consensus back their BANC target (BANC is the female's own connectome). The
importer's `mn_outputs.csv` still gave them the MANC muscle, so any tool reading the raw table
saw a different MN complement from the body's. The levRest v1 slow-class selector did (3 tarsus
depressors wrongly selected; 6 hind accessory flexors missed).

**What.**
- `fly_motor::resolve_target` always keeps BANC's `peripheral_target_type`; `MancRule` and
  `map_mn_rule` are removed. A curated MANC disagreement found on both sides is recorded as
  `two_sided` by `fly_motor::mark_two_sided` (was `bilateral_consensus`, MANC chosen). The reason
  text is `BANC_TWO_SIDED`.
- A test reads the row-3 entries of `fly_body.hpp` and checks that the importer gives each MN
  the target, DOFs, model units and action of its row, and records the MANC muscle the row's
  evidence names.
- No change to the body or a network. Output labels carry no muscle, and the spiking classes
  match cell types, not muscles. The generated tables (`kMnOutputs`, `fly_ltm_units_table.hpp`)
  are not regenerated here. A regeneration would drop the 3 stale T3 rows from the LTM table
  (95 -> 92); `assign_ltm_kinetics` already skips them because it selects by the fixed target.

