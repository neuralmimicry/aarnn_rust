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
