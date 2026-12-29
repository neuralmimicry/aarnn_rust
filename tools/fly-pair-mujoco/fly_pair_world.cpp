// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// MuJoCo world for two biomimetic Drosophila bodies (female BANC body, male CNS body) driven
// in lock-step by two AARNN networks (examples/fly_pair_brains.rs).
//
// The body layer is the Webots fleet controller's own Webots-free code from
// simulation_environment (vendor/se, see vendor/se/SE_COMMIT): the drosophila_mn_muscles_v1
// decoder (FlyMotorMap), Hill-type leg muscles, proboscis muscles, wing motor and
// quasi-steady aerodynamics, the spike drive, and the drosophila_senses_v1 organs
// (FlySenses). Only the I/O is new: this file plays the part of fly_body_io.hpp and
// fly_senses_io.hpp for MuJoCo (joint angles and velocities from qpos/qvel, torques through
// motor actuators, kinematic wing joints posed through qpos, aerodynamic force through
// xfrc_applied, contacts from mjData.contact classified by body, surface chemistry from the
// model's <custom><text name="nm:<body>" data="nm_substances: ..."/> entries).
//
// Protocol (binary, stdin/stdout, one frame = frame_ms of model time):
//   world -> brains: for each fly (female, then male): n_sensory bytes (1 = the afferent
//                    fired since the previous frame; with --photoreceptor-io graded, each
//                    photoreceptor channel instead carries its graded depolarisation as a
//                    level 0..255 = 0..60 mV above dark rest, vendor/se/LOCAL_CHANGES.md).
//                    A network imported with afferent_inputs has one byte per afferent
//                    (labels <channel>@<cell id>); --afferent-trains renewal gives each its
//                    own renewal train (1 ms dead time, ESTIMATED; --afferent-seed N), the
//                    default "phase" keeps the deterministic phase accumulator. The dead time
//                    exceeds a frame (0.71 real ms), so a byte never stands for two spikes.
//   brains -> world: for each fly: n_output bytes (1 = the MN spiked during the frame)
// The world writes the senses of frame k, reads the spikes of frame k, steps frame_ms, and
// writes the senses of frame k + 1.
//
// Known gap: the abdomen. The brain-to-body I/O is incomplete for the abdomen. Every abdominal
// MN is inert (female 168, male 214: no muscle or direction is known for any of them, and
// those of the abdominal nerve trunk have no side either, vendor/se/fly_body.hpp), so in the
// closed loop the abdomen moves only passively, on the estimated hinge below. No arbitrary
// MN-to-muscle key is used. Sources (according to PubMed, full texts checked 22 Dec 2026):
//   - Cheong et al. 2026 eLife (MANC), doi:10.7554/eLife.96084: "Abdominal MNs exiting
//     through AbN2-4 and AbNT, while reconstructed, grouped, and organized into serial sets,
//     remain unidentified and will require future identification efforts."
//   - Bates et al. 2026 Nature (BANC), doi:10.1038/s41586-026-10735-w: "The majority of
//     neurons that leave or enter the abdominal nerves are of unknown peripheral identity";
//     they are typed against FAbG, an unpublished connectome of the female abdominal ganglion,
//     and named EFF because motor and visceral neurons were hard to tell apart; the
//     abdomen-positioning cluster "may be a female-dimorphic abdominal-bending pool".
//   - A nerve does not give a direction: of the five dHb9-expressing MN axons in the A2 nerve
//     of a newly eclosed adult, three go to ventral and two to dorsal muscles (Banerjee et al.
//     2016, doi:10.1002/dneu.22400); the male dsx/vGlut MNs of the abdominal nerve trunk
//     reach both the ventral and the dorsal A6 longitudinal muscles (Pavlou et al. 2016,
//     doi:10.7554/eLife.20713).
//   - Only a muscle group is tied to a movement: blocking the ventral abdominal muscles' MNs
//     cut abdominal movement by 78 % and abolished the full curl towards the thorax (Pons et
//     al. 2017, doi:10.3389/fncel.2017.00371; lateral muscles compress the abdomen, dorsal
//     ones retract the tergites, Miller 1950 as cited there).
// A muscle map of the abdominal MNs (the FAbG connectome, once published) would close it.
//
// Estimated: the abdomen hinge (ESTIMATED, 23 Dec 2026, owner decision). abdomen_pitch is a
// passive spring and damper standing for the cuticle, the intersegmental membrane and the
// passive muscle and tendon of the thorax-abdomen junction (flybody's seven abdominal pitch
// joints lumped into one, tools/drosophila-body). No drive and no setpoint: it rests at
// flybody's neutral angle. Values are real fly, female; the male's are Froude-scaled like his
// other joints (k x 0.88^4, c x 0.88^4.5), which equals his own m g L over the same sag.
// Generator: tools/drosophila-body/src/fly.rs ABDOMEN_HINGE_K / _C; body XMLs regenerated.
//   Stiffness, route (i), static equilibrium: k = m g L / theta_sag.
//     m = 0.450 mg, the model abdomen (flybody weighed 0.38 mg in a 0.983 mg female, Vaxenburg
//       et al. 2025 Nature, doi:10.1038/s41586-025-09029-4); the male model's is 0.307 mg.
//     L = 0.588 mm, its centre of mass from the hinge (model; male 0.518 mm); g = 9.81 m/s^2.
//     theta_sag = 5 degrees. No standing abdomen angle has been measured for any fly (none
//       found on PubMed). Free-flying females hold it 10.1 +- 5.3 degrees below the body axis,
//       varying +-15 degrees (Berthe & Lehmann 2015 J Exp Biol, doi:10.1242/jeb.122408), and
//       the one passive thorax-abdomen joint that has been measured (hawkmoth, route ii) lets
//       its own abdomen sag 4.8 (male) to 10.2 (female) degrees under its weight.
//     -> k = 2.98e-8 N m/rad (29.8 uN mm/rad); male 1.79e-8. Sag 2.5-10 degrees: 1.5-6.0e-8.
//   Stiffness, route (ii), scaling a measured joint:
//     - The same joint in Manduca sexta, dead moths: 0.0023 +- 0.00072 N m/rad (Bustamante et
//       al. 2022 Integr Org Biol, doi:10.1093/iob/obac039; their abdomen 3.8 cm long, 1.5 cm
//       wide, centre of mass 1.9 cm from the joint, weighing 1.0 g (male) to 2.2 g (female)).
//       Scaled by size^3 to size^4, with size the abdomen's length, width, centre-of-mass
//       lever or mass^(1/3): 2.1e-9 to 5.8e-7 N m/rad, median 5.0e-8. Width^4 (2.4e-8, sag
//       6.3 degrees), mass^(4/3) (3.6e-8, 4.1 degrees) and lever^3 (6.8e-8, 2.2 degrees) fall
//       in or at the edge of route (i)'s band.
//     - The fly's own leg joints: 0.11-3.2 uN mm/rad (Wang et al. 2025 bioRxiv,
//       doi:10.1101/2025.04.29.651225, Table 1). Scaled by the junction's diameter (0.85 mm
//       against a coxa's 0.15 mm, model) to the 3rd-4th power: 1.7e-7 to 9.7e-7, stiffer
//       (sag under 1 degree). Leg joints are muscle-dominated and built differently, so this
//       is the weakest route.
//   Chosen 2.98e-8 N m/rad. Plausible range 1.5e-8 to 6.0e-8 (where the routes agree); every
//   variant of every route together spans 2e-9 to 1e-6.
//   Damping: c = k x tau, tau the relaxation time c / k of the same hawkmoth joint, taken as a
//     tissue property that does not change with size.
//     Central: tau = eta / kappa = 0.612 s, from Bustamante et al.'s parameter table (PMC full
//       text checked 23 Dec 2026): kappa "23000 cm^2 g/(rad s^2)" (2.3e-3 N m/rad) and eta
//       "14075.8 cm^2 g/s", "From Dyhr et al. (2013)" (1.41e-3 N m s/rad). The only damping
//       figure checked against a published text. -> c = 1.82e-8 N m s/rad (18.2 uN mm s/rad);
//       with I = 2.02e-13 kg m^2 about the hinge (model) that is zeta about 118: an overdamped
//       return with a 0.61 s time constant, no ringing. Insect passive joints return slowly:
//       passive extensions "usually continued at very low velocities for several seconds"
//       (locust femur-tibia, Ache & Matheson 2013 Curr Biol, PMID 23871240,
//       doi:10.1016/j.cub.2013.06.024); a fly's limb takes about 350 ms to reach its passive
//       configuration after its MNs are silenced (Wang et al. 2025, active decay included);
//       viscoelastic transient passive force tens of times the steady value (von Twickel et
//       al. 2019 Curr Biol, PMID 30581019, doi:10.1016/j.cub.2018.11.016). Hooper et al.
//       2009 J Neurosci (PMID 19339606, doi:10.1523/JNEUROSCI.5510-08.2009) and Zakotnik et
//       al. 2006 J Neurosci (PMID 16687491, doi:10.1523/JNEUROSCI.0161-06.2006; "passive
//       muscle force and viscous joint damping were sufficient and necessary") give no time
//       constant in their abstracts and their full texts could not be read. None contradicts.
//     Lower bound: tau = 8.1 ms (c = 2.41e-10, zeta 1.55), derived from an unverified zeta /
//       omega0 (summariser): Dyhr et al. 2013 J Exp Biol (doi:10.1242/jeb.077644) reported,
//       as read through a page summariser (the publisher blocks automated access, the PubMed
//       abstract has no values), zeta 0.267 +- 0.025 and omega0 65.8 +- 9.6 rad/s for killed
//       moths, so tau = 2 zeta / omega0. It contradicts the tabulated eta, which with
//       Bustamante's own kappa and abdomen (1.79 g, 1.9 cm lever) gives zeta about 16: the two
//       differ 75-fold and cannot both describe the joint.
//     Range for the sensitivity runs: tau 8.1 ms, 100 ms (insect leg joints' scale), 0.612 s.
//     The integrator handles it: abdomen_hinge_stability.py (thorax welded, contacts off,
//     0.0625 ms, Euler with implicit damping) reaches 63 % of the 4.96 degree static sag in
//     0.619 s (c / k 0.612), no overshoot, no warnings; at 8.1 ms in 9 ms, at 100 ms in 102 ms.
//     Not modelled: the slow viscoelastic creep after a stretch, which needs a viscoelastic
//     element rather than one damper.
//   Before: flybody's seven joints lumped, 7.1e-10 N m/rad and 1.4e-10 N m s/rad, which would
//   need a 208 degree sag to carry the abdomen: it rested on the surface.
//   Sensitivity: SENSITIVITY_PENDING
//   Webots PROTOs and the other engines: the generator writes these values into the PROTOs'
//   springConstant / dampingConstant at their next regeneration; the committed PROTOs still
//   carry flybody's.
//
// Known gap: leg musculoskeletal coverage. The leg muscles (vendor/se/fly_muscles.hpp) are the
// front-leg musculoskeletal model of Ozdil et al. 2026 (peak forces, tendon paths, moment
// arms). The middle and hind legs reuse the left front leg's muscles, mirrored onto each leg's
// own neutral pose, because there are no T2/T3 musculoskeletal data. The brain can move a DOF
// only as hard as the muscles of its mapped MNs pull, and several directions have almost
// nothing. Capacity per leg DOF (foot_adhesion_tests "capacity", 23 Dec 2026, feet/leg_cal:
// the MN tables by bilateral consensus, the tibia flexors calibrated on every leg and the
// middle legs' TTM pool to Zumstein 2004; vendor/se/LOCAL_CHANGES.md): every
// non-inert MN of the DOF fully excited at the neutral pose, force-length and force-velocity
// at 1 (an upper bound), as a fraction of the DOF's torque clamp, each way (+ / - = the joint's
// positive / negative qpos direction; FTi + is flexion), with the number of MNs whose net
// torque on the DOF is each way:
//   Clamps (uN mm real, female / male): ThC and CTr 30.0 / 18.0, FTi 20.0 / 12.0, TiTa 5.0 /
//   3.0, except where the muscle limit is higher: FTi front 51.8 / 31.1, middle 55.1 / 33.1,
//   hind 92.9 / 55.7; middle CTr pitch 204.2 / 122.5 and roll 118.6 / 71.1. A fraction of a
//   raised clamp is a smaller share of a larger torque: the middle CTr pitch - (0.023 of
//   204.2) is the same 4.6 uN mm as before (0.154 of 30).
//   DOF              female +     -   MNs + / -  |  male +     -   MNs + / -
//   lf_thc_yaw          0.038  0.239    2 / 11   |       0.038  0.239    2 / 11
//   lf_thc_pitch        0.265  0.076    7 / 6    |       0.265  0.076    7 / 6
//   lf_thc_roll         0.212  0.076    4 / 9    |       0.212  0.076    4 / 9
//   lf_ctr_pitch        0.273  0.154    8 / 11   |       0.273  0.154    8 / 11
//   lf_ctr_roll         0.180  0.009   17 / 2    |       0.180  0.009   17 / 2
//   lf_fti              0.763  0.202   18 / 2    |       0.763  0.202   15 / 2
//   lf_tita             0.418  0.209    9 / 2    |       0.418  0.209   13 / 2
//   lm_thc_yaw          0.038  0.155    3 / 6    |       0.038  0.195    4 / 7
//   lm_thc_pitch        0.232  0.004    7 / 2    |       0.265  0.004    9 / 2
//   lm_thc_roll         0.212  0.006    4 / 5    |       0.212  0.035    4 / 7
//   lm_ctr_pitch        0.836  0.023    8 / 10   |       0.836  0.023    8 / 9
//   lm_ctr_roll         0.889  0.002   16 / 2    |       0.889  0.002   15 / 2
//   lm_fti              0.763  0.189   16 / 2    |       0.763  0.189   15 / 2
//   lm_tita             0.616  0.308   13 / 1    |       0.616  0.308   11 / 1
//   lh_thc_yaw          0.038  0.195    4 / 7    |       0.038  0.195    2 / 8
//   lh_thc_pitch        0.265  0.004    9 / 2    |       0.265  0.004    8 / 2
//   lh_thc_roll         0.212  0.035    4 / 7    |       0.212  0.035    4 / 6
//   lh_ctr_pitch        0.273  0.154    8 / 10   |       0.273  0.154    5 / 9
//   lh_ctr_roll         0.180  0.009   17 / 1    |       0.180  0.009   13 / 1
//   lh_fti              0.763  0.112   14 / 4    |       0.763  0.112   19 / 2
//   lh_tita             0.440  0.220   13 / 1    |       0.440  0.220   10 / 2
//   rf_thc_yaw          0.038  0.239    2 / 11   |       0.038  0.239    2 / 9
//   rf_thc_pitch        0.265  0.076    7 / 6    |       0.265  0.076    5 / 6
//   rf_thc_roll         0.212  0.076    4 / 9    |       0.212  0.076    2 / 9
//   rf_ctr_pitch        0.273  0.154    8 / 11   |       0.273  0.154    8 / 10
//   rf_ctr_roll         0.180  0.009   17 / 2    |       0.180  0.009   16 / 2
//   rf_fti              0.763  0.202   18 / 2    |       0.763  0.202   14 / 2
//   rf_tita             0.418  0.209   10 / 2    |       0.418  0.209   11 / 3
//   rm_thc_yaw          0.038  0.195    4 / 7    |       0.038  0.195    4 / 7
//   rm_thc_pitch        0.265  0.004    9 / 2    |       0.265  0.004    9 / 2
//   rm_thc_roll         0.212  0.035    4 / 7    |       0.212  0.035    4 / 7
//   rm_ctr_pitch        0.836  0.023    8 / 10   |       0.836  0.023    8 / 9
//   rm_ctr_roll         0.889  0.002   16 / 2    |       0.889  0.002   15 / 2
//   rm_fti              0.763  0.189   17 / 2    |       0.763  0.189   15 / 2
//   rm_tita             0.616  0.308   11 / 2    |       0.616  0.308    9 / 1
//   rh_thc_yaw          0.038  0.195    3 / 7    |       0.038  0.195    2 / 8
//   rh_thc_pitch        0.265  0.004    8 / 2    |       0.265  0.004    8 / 2
//   rh_thc_roll         0.212  0.035    4 / 6    |       0.212  0.035    4 / 6
//   rh_ctr_pitch        0.273  0.154    8 / 10   |       0.273  0.154    6 / 9
//   rh_ctr_roll         0.180  0.009   17 / 1    |       0.180  0.009   13 / 2
//   rh_fti              0.763  0.112   15 / 3    |       0.763  0.112   18 / 2
//   rh_tita             0.440  0.220   13 / 1    |       0.440  0.220    9 / 1
// Where it is short:
//   - FTi extension: 10.4 uN mm (female) on every leg, the model's uncalibrated extensor (304 uN,
//     0.034 mm arm); no Drosophila extensor force was found to calibrate it. The flexors are
//     calibrated (front: Azevedo et al. 2020's measured force, 39.5 uN mm at the neutral angle,
//     41.7 at 90 degrees; middle and hind: scaled by femur L r^2, 44.4 and 74.7 uN mm at the
//     unit's 90 degrees [S/E]; by MN class, vendor/se/fly_muscles.hpp). Before: middle and hind
//     flexion 0.047 of 20 (0.9 uN mm) against extension 0.522. The accessory tibia flexor MNs
//     have no geometry of their own and share the flexor's one unit.
//   - Middle CTr: pitch + 170.8 uN mm (female), the TTM pool's 164.4 at take-off plus the
//     sternotrochanter MNs; roll + 105.4, because the front-leg unit the TTM pool borrows also
//     rolls the femur (no T2 musculoskeletal data, D19: the roll share is the front leg's).
//     Pitch -: 4.6 uN mm. The front and hind CTr are unchanged (8.2 / 4.6 uN mm).
//   - CTr roll - 0.009 of 30 in the front and hind legs, 0.002 of 118.6 in the middle legs
//     (0.26 uN mm, 2 MNs).
//   - Middle and hind ThC pitch - 0.004 and ThC roll - 0.006-0.035 (front 0.076 and 0.076):
//     those legs have no tergopleural promotor MNs, and the T2/T3 connectome has none either
//     (Cheong et al. 2026 eLife, doi:10.7554/eLife.96084, found no T2/T3 serial homologues
//     of the T1 tergopleural/pleural promotor MNs). Their own promotor muscles are thoracic
//     and are not in the front-leg model.
//   - ThC yaw + 0.038 in every leg (female rm_thc_yaw + has 4 MNs since the MN tables by
//     bilateral consensus; it had none).
// The male's fractions equal the female's wherever the MN sets match (his muscles are hers
// Froude-scaled, D58); where they differ, the MN sets differ.
// Sources for a fix (according to PubMed): leg MN-to-muscle identity for T1 (Azevedo et al.
// 2024 Nature, FANC, doi:10.1038/s41586-024-07389-x; Kuan et al. 2020 Nat Neurosci,
// doi:10.1038/s41593-020-0704-9) and by serial homology for T2/T3 (Cheong et al. 2026: 392
// leg MNs, 142 T1, 119 T2, 131 T3; all T1 and 198 of the 252 T2/T3 MNs given a target);
// leg muscle and tendon anatomy, all legs (Soler et al. 2004 Development,
// doi:10.1242/dev.01527, after Miller 1950); passive joint stiffness of all three legs
// (Wang et al. 2025 bioRxiv, doi:10.1101/2025.04.29.651225); middle-leg jump-muscle force,
// 101 uN (Zumstein et al. 2004 J Exp Biol, doi:10.1242/jeb.01181); tibia force by MN class,
// front leg (Azevedo et al. 2020 eLife, doi:10.7554/eLife.56754). No middle or hind leg
// musculoskeletal model (forces, arms, tendon paths) was found.
//
// usage: fly_pair_world MODEL.xml FEMALE_LABELS.json MALE_LABELS.json OUT_DIR FRAMES
//        [--frame-ms 2] [--trace-every 10] [--placement x y yaw x y yaw]
//        [--foot-adhesion on|off]  (fly_feet.hpp; off is the friction-only control)

#include <mujoco/mujoco.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <map>
#include <sstream>
#include <string>
#include <unistd.h>
#include <unordered_map>
#include <vector>

#include "fly_label_contract.hpp"
#include "fly_muscles.hpp"
#include "fly_proboscis.hpp"
#include "fly_senses.hpp"
#include "fly_song_field.hpp"
#include "fly_wings.hpp"
#include "fly_mn_rate_drive.hpp"
#include "fly_compound_eye.hpp"
#include "fly_feet.hpp"
#include "fly_ltm_units.hpp"

using namespace nm_webots::fly;

namespace {

std::vector<std::string> read_labels(const std::string &path, bool sensory) {
  std::ifstream f(path);
  if (!f) {
    std::cerr << "cannot read " << path << std::endl;
    std::exit(2);
  }
  nlohmann::json doc;
  f >> doc;
  return sensory ? parse_fly_sensory_labels(doc) : parse_fly_output_labels(doc);
}

bool read_exact(int fd, void *buf, std::size_t n) {
  auto *p = static_cast<unsigned char *>(buf);
  while (n > 0) {
    const ssize_t r = ::read(fd, p, n);
    if (r <= 0)
      return false;
    p += r;
    n -= static_cast<std::size_t>(r);
  }
  return true;
}

bool write_exact(int fd, const void *buf, std::size_t n) {
  const auto *p = static_cast<const unsigned char *>(buf);
  while (n > 0) {
    const ssize_t r = ::write(fd, p, n);
    if (r <= 0)
      return false;
    p += r;
    n -= static_cast<std::size_t>(r);
  }
  return true;
}

// x of a world vector in a body frame (MuJoCo xmat: row-major, world = R * local)
void to_local(const mjtNum *r, const double *v, double *out) {
  for (int i = 0; i < 3; ++i)
    out[i] = r[0 * 3 + i] * v[0] + r[1 * 3 + i] * v[1] + r[2 * 3 + i] * v[2];
}

enum class PartKind { leg, head, rostrum, haustellum, lobe, abdomen, thorax };
struct PartRef {
  PartKind kind;
  int leg = -1;
  int index = 0;
};

struct Fly {
  std::string prefix;
  bool male = false;
  std::string lattice_source;           // this fly's eye lattice (file or compiled table)
  std::array<int, 2> ommatidia{0, 0};   // per eye
  std::vector<std::string> out_labels, sens_labels;
  FlyMotorMap map;
  FlyLegMuscles legs;
  FlyProboscisMuscles proboscis;
  FlyWingMuscles wings;
  FlySenses senses;
  FlySpikeDrive drive;      // fleet decoder (--mn-decoder legacy)
  MnRateDrive rate_drive;   // per-spike decoder for the 2 ms loop (default)
  nm_fly_feet::FlyFeet feet;  // pulvillus and claw attachment of the six pretarsi
  nm_fly_eye::FlyCompoundEye eye;  // both compound eyes (off when the network has no eye channel)
  double next_eye_ms = 0.0;
  SubstanceTable cuticle;
  const SubstanceTable *cuticle_ptr = nullptr;  // own cuticle entry in body_surface
  // physics steps with any contact on the other fly, and with its cuticle on a tarsus or lobe
  std::uint64_t touch_other_steps = 0, tarsal_taste_other_steps = 0, lobe_taste_other_steps = 0;
  // hearing (fly_song_field.hpp): loudest near-field particle velocity of the other fly's
  // wings at either arista (real mm/s), and steps with it above JO-A/B's low threshold
  double heard_max_mm_s = 0.0;
  std::uint64_t heard_steps = 0;
  // model indices
  int root = -1, head = -1, rostrum = -1, abdomen = -1;
  int free_qpos = -1, free_qvel = -1;
  std::array<int, kDofCount> qadr{}, dadr{}, act{};
  std::array<int, kTarsalJointCount> tata_q{};
  std::unordered_map<int, PartRef> parts;  // body id -> part
  // state
  std::vector<double> q, qdot, torque, exc;
  std::vector<double> qdot_real;
  std::array<double, 6> tata_prev{};
  double head_prev[3] = {0, 0, 0};
  bool started = false;
  WingForce force[2];
  FlySenseInput in;
  std::vector<unsigned char> frame;
  // diagnostics
  std::uint64_t out_spikes = 0, sense_spikes = 0;
  double exc_sum = 0.0;
  std::size_t exc_n = 0;
};

struct Surface {
  SubstanceTable table;
};

// world_diag fields of one fly's hearing (the other fly's wing near field at each arista,
// mm/s and Hz per carrier) and the cVA it smells (dilution-equivalent at each antenna)
struct HearingDiag {
  const Fly &f;
};
std::ostream &operator<<(std::ostream &o, const HearingDiag &h) {
  const FlySenseInput &in = h.f.in;
  const auto cva = static_cast<std::size_t>(kCva);
  // [side][carrier]: the wingbeat fundamental, then its second harmonic
  auto pairs = [&o](const std::array<std::array<double, kSoundCarriers>, 2> &v) {
    o << "[[" << v[0][0] << "," << v[0][1] << "],[" << v[1][0] << "," << v[1][1] << "]]";
  };
  o << ",\"hearing\":{\"mm_s\":";
  pairs(in.sound_mm_s);
  o << ",\"hz\":";
  pairs(in.sound_hz);
  return o << ",\"max_mm_s\":" << h.f.heard_max_mm_s << ",\"steps\":" << h.f.heard_steps
           << "},\"cva\":[" << in.antenna_odour[0].c[cva] << "," << in.antenna_odour[1].c[cva]
           << "]";
}

// world_diag fields of one fly's feet (lf lm lh rf rm rh): claw flexor activation, attached
// pad fraction, holding force and load, both in body weights (load < 0: the leg hangs)
std::string feet_json(const Fly &f) {
  const double weight = body_weight_model_n(f.male);
  std::string out[4];
  for (const auto &foot : f.feet.feet()) {
    const double v[4] = {foot.flex, foot.contact, foot.force / weight, foot.load / weight};
    for (int k = 0; k < 4; ++k) {
      char num[32];
      std::snprintf(num, sizeof num, "%s%.4g", out[k].empty() ? "" : ",", v[k]);
      out[k] += num;
    }
  }
  return "{\"flex\":[" + out[0] + "],\"attached\":[" + out[1] + "],\"hold_bw\":[" + out[2] +
         "],\"load_bw\":[" + out[3] + "]}";
}

struct OdourSource {
  int body = -1;
  OdourTable table;
};

class World {
 public:
  mjModel *m = nullptr;
  mjData *d = nullptr;
  Fly fly[2];
  std::unordered_map<int, const SubstanceTable *> body_surface;  // body id -> chemistry
  std::vector<SubstanceTable> tables;
  std::vector<OdourSource> odours;
  std::vector<int> wet;  // body ids of wet surfaces
  double ambient_rh = 0.5;
  double now_ms = 0.0;
  bool legacy_decoder = false;  // --mn-decoder legacy: the fleet's 600 ms spike trace
  nm_fly_feet::GripMap grips;       // how pads and claws hold on each geom
  nm_fly_feet::FootConfig foot_cfg;
  nm_fly_eye::EyeScene scene;
  double eye_ms = 2.0;  // compound-eye frame period (model ms); 0 = eyes off
  PhotoreceptorIo pr_io = PhotoreceptorIo::spike;
  bool photon_noise = true;
  // --afferent-trains: how spiking channels turn rates into spikes (vendor/se/fly_senses.hpp)
  AfferentTrains trains = AfferentTrains::phase;
  std::uint64_t trains_seed = 0;
  // --female-eye-lattice / --male-eye-lattice: each fly's own eye (examples/fly_eye_lattice.rs
  // from its connectome); empty = the compiled NeuroMechFly table
  std::string eye_lattice[2];
  // --puppet-male (verification only): the male's root is moved along a line as a visual
  // stimulus for the female; its legs, wings and brain run as usual
  bool puppet = false;
  double puppet_from[2] = {0, 0}, puppet_to[2] = {0, 0}, puppet_t_ms[2] = {0, 0};
  double puppet_yaw = 0.0, puppet_z = 0.0;

  int body(const std::string &name) const { return mj_name2id(m, mjOBJ_BODY, name.c_str()); }

  // Test fixtures only (the foot tests; empty in the closed loop): every joint whose name ends
  // with one of these suffixes is held at its reference position by a joint equality
  // constraint (solver reference: time constant, damping ratio), added when the model loads.
  struct JointLock {
    std::string suffix;
    double timeconst = 0.0, dampratio = 1.0;
  };
  std::vector<JointLock> joint_locks;
  std::vector<std::string> locked_joints;  // the joints held, after load()

  void load(const std::string &xml) {
    char err[1000] = "";
    m = mj_loadXML(xml.c_str(), nullptr, err, sizeof(err));
    if (!m) {
      std::cerr << "MuJoCo load error: " << err << std::endl;
      std::exit(2);
    }
    if (!joint_locks.empty()) {
      mjSpec *spec = mj_parseXML(xml.c_str(), nullptr, err, sizeof(err));
      if (!spec) {
        std::cerr << "MuJoCo parse error: " << err << std::endl;
        std::exit(2);
      }
      for (int j = 0; j < m->njnt; ++j) {
        const char *n = mj_id2name(m, mjOBJ_JOINT, j);
        const std::string name = n ? n : "";
        for (const JointLock &l : joint_locks) {
          if (l.suffix.empty() || name.size() < l.suffix.size() ||
              name.compare(name.size() - l.suffix.size(), l.suffix.size(), l.suffix) != 0)
            continue;
          mjsEquality *eq = mjs_addEquality(spec, nullptr);
          eq->type = mjEQ_JOINT;
          mjs_setString(eq->name1, name.c_str());
          for (int k = 0; k < mjNEQDATA; ++k)
            eq->data[k] = 0.0;  // no second joint: held at its reference position
          eq->solref[0] = l.timeconst;
          eq->solref[1] = l.dampratio;
          locked_joints.push_back(name);
          break;
        }
      }
      mj_deleteModel(m);
      m = mj_compile(spec, nullptr);
      mj_deleteSpec(spec);
      if (!m) {
        std::cerr << "MuJoCo compile error with the joint locks" << std::endl;
        std::exit(2);
      }
    }
    if (err[0])
      std::cerr << "MuJoCo warning: " << err << std::endl;
    d = mj_makeData(m);
    scene.configure(m);
    grips.configure(m);
    // surface chemistry and odour sources: <custom><text name="nm:<body>" data="..."/>
    tables.reserve(static_cast<std::size_t>(m->ntext) + 2);
    for (int t = 0; t < m->ntext; ++t) {
      const char *name = m->names + m->name_textadr[t];
      if (std::strncmp(name, "nm:", 3) != 0)
        continue;
      const int b = body(name + 3);
      if (b < 0) {
        std::cerr << "[world] " << name << ": no such body" << std::endl;
        continue;
      }
      const std::string data(m->text_data + m->text_adr[t], static_cast<std::size_t>(m->text_size[t]));
      std::vector<std::string> unknown;
      const SubstanceTable s = parse_substances(data, &unknown);
      const OdourTable o = parse_odours(data, &unknown);
      for (const auto &u : unknown)
        std::cerr << "[world] " << name << ": ignored " << u << std::endl;
      if (s.any) {
        tables.push_back(s);
        mark_subtree(b, &tables.back());
        if (s.c[kWater] >= 0.5)
          wet.push_back(b);
      }
      if (o.any)
        odours.push_back({b, o});
      std::cerr << "[world] surface " << (name + 3) << ": " << data << std::endl;
    }
  }

  // A body and its descendants carry the table (a fly's whole cuticle); a nearer entry wins.
  void mark_subtree(int b, const SubstanceTable *t) {
    for (int i = 0; i < m->nbody; ++i) {
      int p = i;
      while (p > 0 && p != b)
        p = m->body_parentid[p];
      if (p == b && !body_surface.count(i))
        body_surface[i] = t;
    }
  }

  void setup_fly(Fly &f, const std::string &prefix, bool male, const std::string &labels_path) {
    f.prefix = prefix;
    f.male = male;
    f.out_labels = read_labels(labels_path, false);
    f.sens_labels = read_labels(labels_path, true);
    f.map = FlyMotorMap::from_labels(f.out_labels);
    // Claw-flexor (LTM) motor units by size-principle rank (fly_ltm_units.hpp); NM_FLY_LTM_CLASSES=0
    // keeps every LTM MN on the default kinetics (diagnostic only).
    const char *ltm_env = std::getenv("NM_FLY_LTM_CLASSES");
    if (!(ltm_env && std::string(ltm_env) == "0")) {
      const auto classes = nm_fly_ltm::assign_ltm_kinetics(f.map);
      std::cerr << "[world] " << prefix << " LTM units slow/intermediate/fast per leg (lf lm lh rf rm rh):";
      for (const auto &c : classes.per_leg)
        std::cerr << " " << c[0] << "/" << c[1] << "/" << c[2];
      std::cerr << ", unranked " << classes.unranked
                << " (derived: size-principle rank (Lesser 2024) with tibia-flexor kinetics (Azevedo 2020); no LTM twitch data)"
                << std::endl;
    }
    // BANC label gaps (vendor/se/fly_body.hpp kLabelGapFixes, LOCAL_CHANGES.md): the relabelled MNs, and
    // every class still present on one side of a leg pair only (a flexor class share is not moved).
    std::cerr << "[world] " << prefix << " label-gap fixes applied: " << f.map.label_gap_fixes() << std::endl;
    for (const auto &gap : f.map.side_gaps())
      std::cerr << "[world] " << prefix << " LABEL GAP (MNs on one side of the pair only): " << gap << std::endl;
    f.legs.configure(f.map, male);
    static bool capacities_logged[2] = {false, false};  // once per sex and process (test benches reset)
    if (!capacities_logged[male ? 1 : 0]) {
      capacities_logged[male ? 1 : 0] = true;
      // leg capacities (fly_muscles.hpp, LOCAL_CHANGES.md "ThC protraction and retraction ..."),
      // female uN mm at neutral: target and gain per leg
      std::ostringstream os;
      os << std::setprecision(3);
      for (int l = 0; l < 6; ++l) {
        const auto &c = f.legs.calibration(static_cast<nm_webots::fly::Leg>(l));
        os << " " << nm_webots::fly::kLegPrefix[l] << " thc +" << c.thc_target[1] << "(x" << c.thc_gain[1] << ")/-"
           << c.thc_target[2] << "(x" << c.thc_gain[2] << ") tita " << c.tita_target[0] << "/" << c.tita_target[1]
           << " roll " << c.roll_target << "(x" << c.roll_gain[0] << "/x" << c.roll_gain[1] << ");";
      }
      std::cerr << "[world] " << prefix << " leg capacities (own leg geometry; CTr roll "
                << nm_webots::fly::ctr_roll_level_name(f.legs.roll_level()) << "; estimated [E]):" << os.str()
                << std::endl;
    }
    f.proboscis.configure(f.map, male);
    f.wings.set_sex(male);
    f.wings.configure(f.map);
    f.senses.set_photoreceptor_io(pr_io, photon_noise, male ? 0x6d616c65ull : 0x66656d61ull);
    f.senses.set_afferent_trains(trains, trains_seed ^ (male ? 0x6d616c65ull : 0x66656d61ull));
    nm_fly_eye::EyeLattice lattice = nm_fly_eye::EyeLattice::compiled();
    const std::string &lattice_path = eye_lattice[male ? 1 : 0];
    if (!lattice_path.empty()) {
      std::string err;
      if (!nm_fly_eye::EyeLattice::load(m, prefix, lattice_path, &lattice, &err)) {
        std::cerr << "[world] " << prefix << " eye lattice: " << err << std::endl;
        std::exit(2);
      }
      f.senses.set_eye_ommatidia(lattice.pale);
    }
    f.lattice_source = lattice.source;
    f.ommatidia = {lattice.count(0), lattice.count(1)};
    std::cerr << "[world] " << prefix << " eye lattice: " << lattice.source << ", "
              << lattice.count(0) << " + " << lattice.count(1) << " ommatidia" << std::endl;
    f.wings.set_song(true);  // each wing extends and vibrates from its own side's MNs
    f.senses.configure(f.sens_labels, male);
    // FeCO afferent kind label gaps (vendor/se/fly_senses.hpp kAfferentRelabels; female only)
    std::cerr << "[world] " << prefix << " FeCO afferent relabels applied: " << f.senses.relabelled()
              << " of " << (male ? 0 : kAfferentRelabels.size()) << std::endl;
    if (pr_io == PhotoreceptorIo::graded)
      std::cerr << "[world] " << prefix << " photoreceptors graded: " << f.senses.graded_count()
                << " channels carry a 0..255 depolarisation level, photon shot noise "
                << (photon_noise ? "on" : "off") << std::endl;
    f.drive.resize(f.out_labels.size());
    f.rate_drive.configure(f.map, male);
    f.q.assign(kDofCount, 0.0);
    f.qdot.assign(kDofCount, 0.0);
    f.torque.assign(kDofCount, 0.0);
    f.qdot_real.assign(kDofCount, 0.0);
    f.exc.assign(f.out_labels.size(), 0.0);
    f.frame.assign(f.sens_labels.size(), 0);
    if (eye_ms > 0.0 && f.eye.configure(m, prefix, prefix == "f_" ? "m_" : "f_", f.sens_labels, lattice))
      std::cerr << "[world] " << prefix << " compound eyes: " << f.eye.kept()[0].size() << " of "
                << f.eye.count(0) << " + " << f.eye.kept()[1].size() << " of " << f.eye.count(1)
                << " ommatidia kept, frame every " << eye_ms << " ms" << std::endl;
    if (f.feet.configure(m, prefix, f.map, foot_cfg)) {
      std::cerr << "[world] " << prefix << " feet: adhesion " << (foot_cfg.adhesion ? "on" : "OFF (control)")
                << ", " << m->actuator_gainprm[mjNGAIN * f.feet.feet()[0].act] / body_weight_model_n(male)
                << " body weights per foot at full claw flexion; LTM MNs per leg";
      for (const auto &foot : f.feet.feet())
        std::cerr << " " << foot.ltm.size();
      std::cerr << std::endl;
    } else {
      std::cerr << "[world] " << prefix << " feet: this body model has no pads, friction only" << std::endl;
    }
    f.root = body(prefix + "thorax");
    f.head = body(prefix + "head");
    f.rostrum = body(prefix + "rostrum");
    f.abdomen = body(prefix + "abdomen");
    const int fj = mj_name2id(m, mjOBJ_JOINT, (prefix + "root").c_str());
    if (f.root < 0 || f.head < 0 || fj < 0) {
      std::cerr << "[world] " << prefix << ": body not found" << std::endl;
      std::exit(2);
    }
    f.free_qpos = m->jnt_qposadr[fj];
    f.free_qvel = m->jnt_dofadr[fj];
    std::vector<std::string> missing;
    for (int i = 0; i < kDofCount; ++i) {
      const std::string jn = prefix + kDofs[i].motor;
      const int j = mj_name2id(m, mjOBJ_JOINT, jn.c_str());
      const int a = mj_name2id(m, mjOBJ_ACTUATOR, jn.c_str());
      f.qadr[i] = j >= 0 ? m->jnt_qposadr[j] : -1;
      f.dadr[i] = j >= 0 ? m->jnt_dofadr[j] : -1;
      f.act[i] = a;
      // the muscles' torque limit above the motor rating (FTi on every leg, the middle legs'
      // CTr; fly_muscles.hpp leg_muscle_torque_limit): the actuator must pass it
      if (a >= 0) {
        const double lim = f.legs.torque_limit(i);
        if (lim > m->actuator_ctrlrange[2 * a + 1]) {
          m->actuator_ctrlrange[2 * a] = -lim;
          m->actuator_ctrlrange[2 * a + 1] = lim;
        }
      }
      if (j < 0 || (a < 0 && !kDofs[i].kinematic))
        missing.push_back(jn);
    }
    for (int i = 0; i < kTarsalJointCount; ++i) {
      std::string s = kTarsalJoints[i].sensor;
      s = prefix + s.substr(0, s.size() - std::strlen("_sensor"));
      const int j = mj_name2id(m, mjOBJ_JOINT, s.c_str());
      f.tata_q[i] = j >= 0 ? m->jnt_qposadr[j] : -1;
      if (j < 0)
        missing.push_back(s);
    }
    if (!missing.empty()) {
      std::cerr << "[world] " << prefix << " missing:";
      for (const auto &s : missing)
        std::cerr << " " << s;
      std::cerr << std::endl;
      std::exit(2);
    }
    const char *segs[kLegSegments] = {"coxa", "femur", "tibia", "tarsus1", "tarsus_distal"};
    for (int leg = 0; leg < 6; ++leg)
      for (int s = 0; s < kLegSegments; ++s)
        add_part(f, std::string(kLegPrefix[leg]) + "_" + segs[s], {PartKind::leg, leg, s});
    // the claw/pulvillus sphere belongs to the distal tarsus for touch and taste
    if (f.feet.active())
      for (int leg = 0; leg < 6; ++leg)
        add_part(f, std::string(kLegPrefix[leg]) + "_pretarsus", {PartKind::leg, leg, kTarsusDistal});
    add_part(f, "head", {PartKind::head});
    add_part(f, "rostrum", {PartKind::rostrum});
    add_part(f, "haustellum", {PartKind::haustellum});
    add_part(f, "labellum", {PartKind::haustellum});
    add_part(f, "labellum_l", {PartKind::lobe, -1, 0});
    add_part(f, "labellum_r", {PartKind::lobe, -1, 1});
    add_part(f, "abdomen", {PartKind::abdomen});
    add_part(f, "thorax", {PartKind::thorax});
    // own cuticle (the controller never tastes it: no self contacts)
    const auto it = body_surface.find(f.root);
    if (it != body_surface.end()) {
      f.cuticle = *it->second;
      f.cuticle_ptr = it->second;
    }
    std::cerr << "[world] " << prefix << (male ? " male" : " female") << ": outputs "
              << f.out_labels.size() << " (leg " << f.map.leg << ", wing " << f.map.wing
              << ", proboscis " << f.map.proboscis << ", none " << f.map.none << "), sensory "
              << f.sens_labels.size() << " (mapped " << f.senses.mapped() << ", unknown "
              << f.senses.unknown().size() << ", absent " << f.senses.absent().size() << ")"
              << std::endl;
    for (const auto &[reason, outs] : f.map.inert)
      std::cerr << "[world] " << prefix << " inert MNs (" << reason << "): " << outs.size()
                << std::endl;
    for (const auto &[mod, n] : f.senses.modality_counts())
      std::cerr << "[world] " << prefix << " sensory modality " << mod << ": " << n << std::endl;
    if (trains == AfferentTrains::renewal)
      std::cerr << "[world] " << prefix << " afferent trains: renewal (dead time "
                << kAfferentDeadTimeMs << " real ms), " << f.senses.followers()
                << " per-afferent labels share another's transduction" << std::endl;
    // per-afferent labels (`<channel>@<cell id>`): one line per channel
    std::map<std::string, int> unknown;
    for (const auto &u : f.senses.unknown())
      ++unknown[afferent_base(u)];
    for (const auto &[u, n] : unknown)
      std::cerr << "[world] " << prefix << " unknown sensory label " << u
                << (n > 1 ? " (" + std::to_string(n) + " afferent labels)" : std::string()) << std::endl;
  }

  void add_part(Fly &f, const std::string &name, PartRef ref) {
    const int b = body(f.prefix + name);
    if (b < 0) {
      std::cerr << "[world] " << f.prefix << name << ": no such body" << std::endl;
      std::exit(2);
    }
    f.parts[b] = ref;
  }

  void place(Fly &f, double x, double y, double yaw) {
    mjtNum *q = d->qpos + f.free_qpos;
    q[0] = x;
    q[1] = y;
    // z keeps the model's stand height
    q[3] = std::cos(0.5 * yaw);
    q[4] = 0.0;
    q[5] = 0.0;
    q[6] = std::sin(0.5 * yaw);
  }

  // One physics step for both flies: muscles, wing pose and aerodynamics, mj_step, senses.
  void step() {
    const double dt_ms = m->opt.timestep * 1e3;
    for (auto &f : fly)
      pre_step(f, dt_ms);
    drive_puppet();
    mj_step(m, d);
    now_ms += dt_ms;
    for (int k = 0; k < 2; ++k)
      gather(fly[k], fly[1 - k], dt_ms);
  }

  // Verification stimulus: hold the male's root on a line (constant velocity between the
  // two times), keeping its placement height and yaw.
  void drive_puppet() {
    if (!puppet)
      return;
    const Fly &f = fly[1];
    const double t0 = puppet_t_ms[0], t1 = puppet_t_ms[1];
    const double a = t1 > t0 ? std::clamp((now_ms - t0) / (t1 - t0), 0.0, 1.0) : 1.0;
    const bool moving = now_ms > t0 && now_ms < t1;
    mjtNum *q = d->qpos + f.free_qpos;
    mjtNum *v = d->qvel + f.free_qvel;
    for (int i = 0; i < 2; ++i) {
      q[i] = puppet_from[i] + a * (puppet_to[i] - puppet_from[i]);
      v[i] = moving ? (puppet_to[i] - puppet_from[i]) / ((t1 - t0) * 1e-3) : 0.0;
    }
    q[2] = puppet_z;
    q[3] = std::cos(0.5 * puppet_yaw);
    q[4] = 0.0;
    q[5] = 0.0;
    q[6] = std::sin(0.5 * puppet_yaw);
    for (int i = 2; i < 6; ++i)
      v[i] = 0.0;
  }

  // One compound-eye frame per eye_ms: both eyes sample the scene (fly_compound_eye.hpp)
  // and the photoreceptors read it this step.
  void vision(Fly &f) {
    if (!f.eye.active() || now_ms + 1e-9 < f.next_eye_ms)
      return;
    f.eye.sample(m, d, scene);
    f.in.eye_rgb = {f.eye.rgb(0), f.eye.rgb(1)};
    f.in.eye_frame = true;
    f.next_eye_ms += eye_ms;
  }

  void pre_step(Fly &f, double dt_ms) {
    for (int i = 0; i < kDofCount; ++i) {
      f.q[i] = d->qpos[f.qadr[i]] + joint_zero(i);  // anatomical
      f.qdot[i] = d->qvel[f.dadr[i]];                // model rad/s
    }
    if (legacy_decoder)
      f.drive.excitation(now_ms, f.exc);
    else
      f.rate_drive.excitation(now_ms, f.exc);
    for (double e : f.exc)
      f.exc_sum += e;
    f.exc_n += f.exc.size();
    std::fill(f.torque.begin(), f.torque.end(), 0.0);
    f.legs.step(f.exc, f.q.data(), f.qdot.data(), dt_ms, f.torque.data());
    f.proboscis.step(f.exc, dt_ms, f.torque.data());
    f.feet.step(m, d, grips, f.legs, dt_ms);
    for (int i = 0; i < kDofCount; ++i)
      if (f.act[i] >= 0 && !kDofs[i].kinematic)
        d->ctrl[f.act[i]] = f.torque[i];
    f.wings.step(f.exc, dt_ms);
    pose_wings(f);
    apply_aero(f);
  }

  void set_kinematic(int i, const Fly &f, double anatomical) {
    const double v = std::clamp(anatomical, kDofs[i].min_rad, kDofs[i].max_rad) - joint_zero(i);
    d->qpos[f.qadr[i]] = v;
    d->qvel[f.dadr[i]] = 0.0;
  }

  void pose_wings(Fly &f) {
    const double t = f.wings.phase();
    for (int side = 0; side < 2; ++side) {
      const bool right = side == 1;
      const std::string p = right ? "rw_" : "lw_";
      const int s = dof_index(p + "stroke"), dv = dof_index(p + "deviation"),
                pitch = dof_index(p + "pitch");
      const WingEnvelope env = f.wings.envelope(right);
      if (!env.powered || env.vibration) {  // folded, extended or vibrating (song mechanics)
        const WingPose pose = rest_pose(env, folded_wing_pose(right), f.wings.song_phase(right));
        set_kinematic(s, f, pose.stroke);
        set_kinematic(dv, f, pose.deviation);
        set_kinematic(pitch, f, pose.pitch_offset);
        continue;
      }
      const WingPose pose = wing_pose(env, right, f.wings.hover(), t);
      set_kinematic(s, f, pose.stroke);
      set_kinematic(dv, f, pose.deviation);
      set_kinematic(pitch, f, pose.pitch_offset);
    }
  }

  void apply_aero(Fly &f) {
    mjtNum *x = d->xfrc_applied + 6 * f.root;
    std::fill(x, x + 6, 0.0);
    f.force[0] = WingForce{};
    f.force[1] = WingForce{};
    if (!f.wings.flying())
      return;
    const mjtNum *r = d->xmat + 9 * f.root;
    // free-joint qvel: linear velocity in the world frame, angular in the body frame
    const mjtNum *v = d->qvel + f.free_qvel;
    BodyMotion body;
    double lin[3] = {v[0], v[1], v[2]}, lin_local[3];
    to_local(r, lin, lin_local);
    for (int i = 0; i < 3; ++i) {
      body.velocity[i] = lin_local[i];
      body.angular_velocity[i] = v[3 + i];
    }
    const MotorBody &mb = motor_body(f.male);
    for (int side = 0; side < 2; ++side) {
      const bool right = side == 1;
      f.force[side] = wing_force(f.wings.envelope(right), right, f.wings.hover(), body, {}, 32, 4, mb);
      const double *h = right ? mb.wing_hinge_right_real_mm : mb.wing_hinge_left_real_mm;
      const double off[3] = {h[0] * kBodyScale * 1e-3, h[1] * kBodyScale * 1e-3,
                             h[2] * kBodyScale * 1e-3};
      // body frame -> world; force at the hinge, about the body's centre of mass
      double fw[3], mw[3], ow[3];
      for (int i = 0; i < 3; ++i) {
        fw[i] = r[3 * i] * f.force[side].force[0] + r[3 * i + 1] * f.force[side].force[1] +
                r[3 * i + 2] * f.force[side].force[2];
        mw[i] = r[3 * i] * f.force[side].moment[0] + r[3 * i + 1] * f.force[side].moment[1] +
                r[3 * i + 2] * f.force[side].moment[2];
        ow[i] = d->xpos[3 * f.root + i] +
                (r[3 * i] * off[0] + r[3 * i + 1] * off[1] + r[3 * i + 2] * off[2]) -
                d->xipos[3 * f.root + i];
      }
      const double tq[3] = {ow[1] * fw[2] - ow[2] * fw[1], ow[2] * fw[0] - ow[0] * fw[2],
                            ow[0] * fw[1] - ow[1] * fw[0]};
      for (int i = 0; i < 3; ++i) {
        x[i] += fw[i];
        x[3 + i] += mw[i] + tq[i];
      }
    }
  }

  // The physical state the senses transduce (fly_senses_io.hpp for MuJoCo), then update.
  void gather(Fly &f, const Fly &other, double dt_ms) {
    const double stretch = time_stretch();
    FlySenseInput &in = f.in;
    in = FlySenseInput{};
    in.dt_model_ms = dt_ms;
    for (int i = 0; i < kDofCount; ++i) {
      f.q[i] = d->qpos[f.qadr[i]] + joint_zero(i);
      f.qdot[i] = d->qvel[f.dadr[i]];
      f.qdot_real[i] = f.qdot[i] * stretch;
    }
    in.q = f.q.data();
    in.qdot = f.qdot_real.data();
    in.torque = f.torque.data();
    for (int i = 0; i < kTarsalJointCount; ++i) {
      const double v = d->qpos[f.tata_q[i]];
      in.tata[static_cast<std::size_t>(i)] = v;
      in.tata_dot[static_cast<std::size_t>(i)] =
          f.started ? (v - f.tata_prev[static_cast<std::size_t>(i)]) / (dt_ms * 1e-3) * stretch : 0.0;
      f.tata_prev[static_cast<std::size_t>(i)] = v;
    }
    contacts(f, other);
    hearing(f, other);
    motion(f, dt_ms);
    flight(f);
    chemistry_fields(f);
    vision(f);
    in.pump = pump(f);
    f.started = true;
    f.senses.update(in);
  }

  // Near-field sound of beating and vibrating wings at this fly's aristae
  // (fly_song_field.hpp): the particle velocity along each receiver's rotation direction
  // (antenna_geometry push) and its carrier. The sources are the other fly's wings in
  // flight or song, and the fly's own wings in song (the own flight beat is the existing
  // JO vibration term); silent unless a wing motor beats or vibrates a wing.
  void hearing(Fly &f, const Fly &other) {
    FlySenseInput &in = f.in;
    std::array<WingSound, 4> src{};
    bool any = false;
    for (int who = 0; who < 2; ++who) {
      const Fly &g = who == 0 ? other : f;
      const mjtNum *ro = d->xmat + 9 * g.root, *po = d->xpos + 3 * g.root;
      const Vec3 origin{po[0] * 1e3 / kBodyScale, po[1] * 1e3 / kBodyScale,
                        po[2] * 1e3 / kBodyScale};
      const double r_g[9] = {ro[0], ro[1], ro[2], ro[3], ro[4], ro[5], ro[6], ro[7], ro[8]};
      for (int side = 0; side < 2; ++side) {
        const bool right = side == 1;
        const WingEnvelope env = g.wings.envelope(right);
        if (who == 1 && !env.vibration)
          continue;
        const WingSound s = wing_sound(env, right, g.wings.hover(), motor_body(g.male));
        if (!s.any())
          continue;
        src[static_cast<std::size_t>(2 * who + side)] = transformed(s, r_g, origin);
        any = true;
      }
    }
    if (!any)
      return;
    const mjtNum *rh = d->xmat + 9 * f.head, *ph = d->xpos + 3 * f.head;
    const double lr = sense_body(f.male).length_ratio;
    double loudest = 0.0;
    for (int side = 0; side < 2; ++side) {
      const auto si = static_cast<std::size_t>(side);
      const double local[3] = {0.48 * lr, (side == 0 ? 0.09 : -0.09) * lr, 0.04 * lr};
      const AntennaGeometry geo = antenna_geometry(side);
      Vec3 at{0, 0, 0}, push{0, 0, 0};
      for (int i = 0; i < 3; ++i) {
        const auto ii = static_cast<std::size_t>(i);
        at[ii] = ph[i] * 1e3 / kBodyScale;
        for (int j = 0; j < 3; ++j) {
          at[ii] += rh[3 * i + j] * local[j];
          push[ii] += rh[3 * i + j] * geo.push[static_cast<std::size_t>(j)];
        }
      }
      hear(src, at, push, in.sound_mm_s[si], in.sound_hz[si]);
      for (double u : in.sound_mm_s[si])
        loudest = std::max(loudest, u);
    }
    f.heard_max_mm_s = std::max(f.heard_max_mm_s, loudest);
    if (loudest >= 0.5)
      ++f.heard_steps;
  }

  void contacts(Fly &f, const Fly &other) {
    FlySenseInput &in = f.in;
    const mjtNum *rt = d->xmat + 9 * f.root, *pt = d->xpos + 3 * f.root;
    auto local_y = [](const mjtNum *r, const mjtNum *t, const mjtNum *p) {
      const double dd[3] = {p[0] - t[0], p[1] - t[1], p[2] - t[2]};
      return r[1] * dd[0] + r[4] * dd[1] + r[7] * dd[2];
    };
    bool touch = false, tarsal = false, lobe_taste = false;
    for (int c = 0; c < d->ncon; ++c) {
      const mjContact &con = d->contact[c];
      if (con.exclude)
        continue;
      for (int side = 0; side < 2; ++side) {
        const int g_self = con.geom[side], g_other = con.geom[1 - side];
        if (g_self < 0 || g_other < 0)
          continue;
        const int b_self = m->geom_bodyid[g_self], b_other = m->geom_bodyid[g_other];
        const auto it = f.parts.find(b_self);
        if (it == f.parts.end())
          continue;
        const auto st = body_surface.find(b_other);
        const SubstanceTable *touched = st == body_surface.end() ? nullptr : st->second;
        const PartRef &ref = it->second;
        const bool on_other = touched && touched == other.cuticle_ptr;
        touch = touch || on_other;
        const mjtNum *p = con.pos;
        switch (ref.kind) {
          case PartKind::thorax:
            in.thorax_contact[local_y(rt, pt, p) < 0.0 ? 1 : 0] = true;
            break;
          case PartKind::leg: {
            const auto leg = static_cast<std::size_t>(ref.leg);
            in.leg_contact[leg][static_cast<std::size_t>(ref.index)] = true;
            if (ref.index == kTarsus1 && touched)
              in.leg_substance[leg][0] = touched;
            if ((ref.index == kTarsus1 || ref.index == kTarsusDistal) && on_other)
              tarsal = true;
            if (ref.index == kTarsusDistal && touched)
              in.leg_substance[leg][1] = touched;
            break;
          }
          case PartKind::head: {
            const double y = local_y(d->xmat + 9 * f.head, d->xpos + 3 * f.head, p) / kBodyScale * 1e3;
            const std::size_t s = y < 0.0 ? 1 : 0;
            if (std::abs(y) > 0.25 * sense_body(f.male).length_ratio)
              in.eye_contact[s] = true;
            else
              in.head_contact[s] = true;
            break;
          }
          case PartKind::rostrum:
          case PartKind::haustellum:
            in.haustellum_contact = true;
            break;
          case PartKind::lobe: {
            const auto lobe = static_cast<std::size_t>(ref.index);
            in.lobe_contact[lobe] = true;
            if (touched)
              in.lobe_substance[lobe] = touched;
            lobe_taste = lobe_taste || on_other;
            break;
          }
          case PartKind::abdomen: {
            const mjtNum *ra = d->xmat + 9 * f.abdomen, *pa = d->xpos + 3 * f.abdomen;
            const double dd[3] = {p[0] - pa[0], p[1] - pa[1], p[2] - pa[2]};
            double local[3];
            to_local(ra, dd, local);
            if (terminalia_point(local, f.male))
              in.terminalia_contact = true;
            else
              in.abdomen_contact[local_y(rt, pt, p) < 0.0 ? 1 : 0] = true;
            break;
          }
        }
      }
    }
    f.touch_other_steps += touch;
    f.tarsal_taste_other_steps += tarsal;
    f.lobe_taste_other_steps += lobe_taste;
  }

  void motion(Fly &f, double dt_ms) {
    const double stretch = time_stretch();
    FlySenseInput &in = f.in;
    const mjtNum *w = d->qvel + f.free_qvel + 3;  // body-frame angular velocity
    for (int i = 0; i < 3; ++i)
      in.omega_body[static_cast<std::size_t>(i)] = w[i] * stretch;
    const mjtNum *rh = d->xmat + 9 * f.head, *ph = d->xpos + 3 * f.head;
    const double down[3] = {0.0, 0.0, -1.0};
    double g[3], vel[3], a[3];
    to_local(rh, down, g);
    for (int i = 0; i < 3; ++i)
      vel[i] = f.started ? (ph[i] - f.head_prev[i]) / (dt_ms * 1e-3) : 0.0;
    to_local(rh, vel, a);
    if (!f.started) {
      // JO zero (r17): the thorax's own down axis (-z of the root) in the head frame of the
      // neutral start pose, i.e. gravity as an upright fly at rest feels it, wherever placed
      const mjtNum *rr = d->xmat + 9 * f.root;
      const double body_down[3] = {-rr[2], -rr[5], -rr[8]};
      double gu[3];
      to_local(rh, body_down, gu);
      f.senses.set_upright_gravity({gu[0], gu[1], gu[2]});
    }
    for (int i = 0; i < 3; ++i) {
      in.gravity_head[static_cast<std::size_t>(i)] = g[i];
      in.air_head[static_cast<std::size_t>(i)] = -a[i] / stretch;  // still air
      f.head_prev[i] = ph[i];
    }
  }

  void flight(Fly &f) {
    FlySenseInput &in = f.in;
    const auto &wings = f.wings;
    in.beating = wings.flying();
    in.wing_power = std::clamp(wings.power(), 0.0, 1.0);
    const double weight = body_weight_model_n(f.male);
    const double amp = wings.hover().amplitude_deg * kSensePi / 180.0;
    for (int side = 0; side < 2; ++side) {
      const WingEnvelope env = wings.envelope(side == 1);
      if (env.powered && env.frequency_hz > 0.0)
        in.wingbeat_hz = env.frequency_hz;
      in.wing_amplitude[static_cast<std::size_t>(side)] =
          env.powered ? (env.ventral_rad + env.dorsal_rad) / std::max(1e-6, amp) : 0.0;
      const auto &fv = f.force[side].force;
      in.wing_load_bw[static_cast<std::size_t>(side)] =
          std::sqrt(fv[0] * fv[0] + fv[1] * fv[1] + fv[2] * fv[2]) / weight;
    }
  }

  void chemistry_fields(Fly &f) {
    FlySenseInput &in = f.in;
    in.humidity = {ambient_rh, ambient_rh};
    if (odours.empty() && wet.empty())
      return;
    const mjtNum *rh = d->xmat + 9 * f.head, *ph = d->xpos + 3 * f.head;
    const double lr = sense_body(f.male).length_ratio;
    const double ant[3] = {0.48 * lr, 0.09 * lr, 0.04 * lr};
    std::array<std::array<double, 3>, 2> antenna{}, palp{};
    const mjtNum *pr = f.rostrum >= 0 ? d->xpos + 3 * f.rostrum : ph;
    for (int side = 0; side < 2; ++side) {
      const double local[3] = {ant[0], side == 0 ? ant[1] : -ant[1], ant[2]};
      for (int i = 0; i < 3; ++i) {
        double w = 0.0;
        for (int j = 0; j < 3; ++j)
          w += rh[i * 3 + j] * local[j] * kBodyScale * 1e-3;
        antenna[static_cast<std::size_t>(side)][static_cast<std::size_t>(i)] = ph[i] + w;
        palp[static_cast<std::size_t>(side)][static_cast<std::size_t>(i)] =
            pr[i] + (side == 0 ? 1.0 : -1.0) * rh[i * 3 + 1] * 0.08 * lr * kBodyScale * 1e-3;
      }
    }
    auto real_mm = [](const std::array<double, 3> &a, const mjtNum *b) {
      const double dx = a[0] - b[0], dy = a[1] - b[1], dz = a[2] - b[2];
      return std::sqrt(dx * dx + dy * dy + dz * dz) / kBodyScale * 1e3;
    };
    for (const auto &src : odours) {
      const mjtNum *ps = d->xipos + 3 * src.body;  // emitted about the body's centre of mass
      for (int side = 0; side < 2; ++side) {
        const double ra = std::max(1.0, real_mm(antenna[static_cast<std::size_t>(side)], ps));
        const double rp = std::max(1.0, real_mm(palp[static_cast<std::size_t>(side)], ps));
        for (int o = 0; o < kOdourCount; ++o) {
          in.antenna_odour[static_cast<std::size_t>(side)].c[static_cast<std::size_t>(o)] +=
              src.table.c[static_cast<std::size_t>(o)] / ra;
          in.palp_odour[static_cast<std::size_t>(side)].c[static_cast<std::size_t>(o)] +=
              src.table.c[static_cast<std::size_t>(o)] / rp;
        }
        in.antenna_odour[static_cast<std::size_t>(side)].any = true;
        in.palp_odour[static_cast<std::size_t>(side)].any = true;
      }
    }
    for (int b : wet) {
      const mjtNum *ps = d->xpos + 3 * b;
      for (int side = 0; side < 2; ++side) {
        const double r = std::max(0.5, real_mm(antenna[static_cast<std::size_t>(side)], ps));
        auto &h = in.humidity[static_cast<std::size_t>(side)];
        h = std::min(1.0, h + (1.0 - ambient_rh) * 0.5 / r);
      }
    }
  }

  static double pump(const Fly &f) {
    double a = 0.0;
    for (const auto &unit : f.proboscis.units()) {
      if (unit.cls < 0)
        continue;
      const std::string name = kProboscisMuscles[static_cast<std::size_t>(unit.cls)].name;
      if (name == "MN11D" || name == "MN11V" || name == "MN12D" || name == "MN12V")
        a = std::max(a, f.proboscis.activation(static_cast<std::size_t>(unit.output)));
    }
    return a;
  }
};

// The eye lattice in the shared "aarnn-ommatidia-lattice-v1" format: ommatidium axes in
// the head frame (+x anterior, +y left, +z dorsal) from the compiled NeuroMechFly table and
// the MJCF eye cameras, with axial hex coordinates when the table's column order is the
// radius-15 hexagon (column lengths 16..31..16).
bool dump_eye_lattice(const mjModel *m, const std::string &path) {
  using nm_fly_eye::axis_in_camera;
  const int n = kOmmatidiumCount;
  auto angle = [](const double *a, const double *b) {
    return std::acos(std::clamp(a[0] * b[0] + a[1] * b[1] + a[2] * b[2], -1.0, 1.0));
  };
  // interommatidial angle: median nearest-neighbour angle
  std::vector<double> nn(static_cast<std::size_t>(n), 10.0);
  for (int i = 0; i < n; ++i)
    for (int j = 0; j < n; ++j)
      if (i != j)
        nn[static_cast<std::size_t>(i)] =
            std::min(nn[static_cast<std::size_t>(i)], angle(kOmmatidia[i].dir, kOmmatidia[j].dir));
  std::vector<double> sorted = nn;
  std::sort(sorted.begin(), sorted.end());
  const double dphi = sorted[sorted.size() / 2];
  // hex: columns of the radius-15 hexagon in table order (axial q = column, r along it;
  // neighbours (+-1, 0), (+1, -1), (-1, +1), (0, +-1)), checked against the axes: every
  // neighbour pair within 1.75 dphi (the table's equatorial seam reaches 1.6 dphi)
  const int N = 15;
  std::vector<std::array<int, 2>> hex(static_cast<std::size_t>(n));
  bool hex_ok = n == 3 * N * (N + 1) + 1;
  if (hex_ok) {
    int i = 0;
    for (int q = -N; q <= N; ++q)
      for (int k = 0; k < 2 * N + 1 - std::abs(q); ++k, ++i)
        hex[static_cast<std::size_t>(i)] = {q, std::max(-N, -q - N) + k};
    std::map<std::pair<int, int>, int> at;
    for (int k = 0; k < n; ++k)
      at[{hex[static_cast<std::size_t>(k)][0], hex[static_cast<std::size_t>(k)][1]}] = k;
    const int dq[6] = {1, 1, 0, 0, -1, -1}, dr[6] = {0, -1, 1, -1, 0, 1};
    int bad = 0, pairs = 0;
    double worst = 0.0;
    for (int k = 0; k < n; ++k)
      for (int e = 0; e < 6; ++e) {
        const auto it = at.find({hex[static_cast<std::size_t>(k)][0] + dq[e], hex[static_cast<std::size_t>(k)][1] + dr[e]});
        if (it == at.end())
          continue;
        ++pairs;
        const double a = angle(kOmmatidia[k].dir, kOmmatidia[it->second].dir);
        worst = std::max(worst, a);
        if (a > 1.75 * dphi)
          ++bad;
      }
    std::cerr << "[lattice] hex: " << pairs << " neighbour pairs, widest " << worst * 180.0 / M_PI
              << " deg, " << bad << " beyond 1.75 dphi" << std::endl;
    hex_ok = bad == 0;
  }
  std::ofstream o(path);
  if (!o)
    return false;
  o.precision(9);
  o << "{\"schema\":\"aarnn-ommatidia-lattice-v1\",\"species\":\"drosophila_melanogaster\","
    << "\"source\":\"NeuroMechFly v2 eye model (flygym a63dc91a7ce432452e6521c2f3dcc1a7c2c7c6bc, "
       "Apache-2.0, Lobato-Rios et al. 2022; Wang-Chen et al. 2024), as compiled in sim-env "
       "fly_sense_tables.hpp; mounts from the MJCF eye cameras (8 x real scale)\","
    << "\"frame\":\"head: +x anterior, +y left, +z dorsal; az_rad = atan2(y, x), el_rad = asin(z)\","
    << "\"acceptance_fwhm_rad\":" << 4.5 * M_PI / 180.0 << ",\"interommatidial_rad\":" << dphi
    << ",\"label_pattern\":\"dros_s_eye_{l|r}_{id:03}_{r16|r7|r8}\",\"eyes\":[";
  double max_sex_diff = 0.0;
  for (int s = 0; s < 2; ++s) {
    o << (s ? "," : "") << "{\"side\":\"" << (s == 0 ? "left" : "right") << "\",\"mounts\":{";
    std::array<std::vector<double>, 2> dirs;
    for (int sex = 0; sex < 2; ++sex) {
      const std::string cn = std::string(sex == 0 ? "f_" : "m_") + (s == 0 ? "l_eye_cam" : "r_eye_cam");
      const int c = mj_name2id(m, mjOBJ_CAMERA, cn.c_str());
      if (c < 0)
        return false;
      mjtNum R[9];
      mju_quat2Mat(R, m->cam_quat + 4 * c);
      auto to_head = [&](const double *v, double *out) {
        for (int r = 0; r < 3; ++r)
          out[r] = R[3 * r] * v[0] + R[3 * r + 1] * v[1] + R[3 * r + 2] * v[2];
      };
      const double fwd[3] = {0, 0, -1};
      double ax[3];
      to_head(fwd, ax);
      const mjtNum *p = m->cam_pos + 3 * c;
      o << (sex ? "," : "") << "\"" << (sex == 0 ? "female" : "male") << "\":{\"camera\":\"" << cn
        << "\",\"pos_head_m\":[" << p[0] << "," << p[1] << "," << p[2]
        << "],\"axis_az_rad\":" << std::atan2(ax[1], ax[0]) << ",\"axis_el_rad\":"
        << std::asin(std::clamp(ax[2], -1.0, 1.0)) << "}";
      dirs[static_cast<std::size_t>(sex)].resize(3 * static_cast<std::size_t>(n));
      for (int i = 0; i < n; ++i) {
        double cam[3];
        axis_in_camera(s, i, cam);
        to_head(cam, &dirs[static_cast<std::size_t>(sex)][3 * static_cast<std::size_t>(i)]);
      }
    }
    for (int i = 0; i < n; ++i)
      max_sex_diff = std::max(max_sex_diff, angle(&dirs[0][3 * static_cast<std::size_t>(i)],
                                                   &dirs[1][3 * static_cast<std::size_t>(i)]));
    o << "},\"ommatidia\":[";
    for (int i = 0; i < n; ++i) {
      const double *v = &dirs[0][3 * static_cast<std::size_t>(i)];
      o << (i ? "," : "") << "{\"id\":" << i;
      if (hex_ok) {
        // the right eye mirrors the left (same id, same hex; q runs the other way round the head)
        o << ",\"hex\":[" << hex[static_cast<std::size_t>(i)][0] << ","
          << hex[static_cast<std::size_t>(i)][1] << "]";
      }
      o << ",\"az_rad\":" << std::atan2(v[1], v[0]) << ",\"el_rad\":"
        << std::asin(std::clamp(v[2], -1.0, 1.0)) << ",\"pale\":" << (kOmmatidia[i].pale ? "true" : "false")
        << ",\"channels\":[\"R1-6\",\"R7\",\"R8\"]}";
    }
    o << "]}";
  }
  o << "]}\n";
  std::cerr << "[lattice] wrote " << path << ": " << n << " ommatidia per eye, dphi "
            << dphi * 180.0 / M_PI << " deg, hex " << (hex_ok ? "yes" : "no")
            << ", female vs male axes differ by at most " << max_sex_diff * 180.0 / M_PI << " deg"
            << std::endl;
  return true;
}

}  // namespace

#ifndef FLY_PAIR_WORLD_LIBRARY  // the tests include this file for World and Fly
int main(int argc, char **argv) {
  if (argc < 6) {
    std::cerr << "usage: fly_pair_world MODEL.xml FEMALE_LABELS.json MALE_LABELS.json OUT_DIR FRAMES "
                 "[--frame-ms 2] [--trace-every 10] [--mn-decoder rate|legacy] "
                 "[--placement xf yf yawf xm ym yawm] [--eye-ms 2 (0 = eyes off)] "
                 "[--eye-trace] [--puppet-male x0 y0 x1 y1 t0_ms t1_ms] "
                 "[--dump-eye-lattice PATH] [--photoreceptor-io spike|graded] [--photon-noise on|off] "
                 "[--female-eye-lattice PATH] [--male-eye-lattice PATH] [--foot-adhesion on|off] "
                 "[--afferent-trains phase|renewal] [--afferent-seed N]"
              << std::endl;
    return 2;
  }
  const std::string model = argv[1], out_dir = argv[4];
  const long frames = std::atol(argv[5]);
  double frame_ms = 2.0;
  int trace_every = 10;
  double place[6] = {0.0, 0.0, 0.0, -0.03, 0.0, 0.0};
  bool legacy = false;
  double eye_ms = -1.0;  // default: one eye frame per brain frame
  bool eye_trace = false;
  bool puppet = false;
  double puppet_args[6] = {0, 0, 0, 0, 0, 0};
  std::string lattice_out;
  PhotoreceptorIo pr_io = PhotoreceptorIo::spike;
  bool photon_noise = true;
  bool foot_adhesion = true;
  AfferentTrains trains = AfferentTrains::phase;
  std::uint64_t trains_seed = 0;
  std::string eye_lattice[2];
  for (int i = 6; i < argc; ++i) {
    const std::string a = argv[i];
    if (a == "--frame-ms" && i + 1 < argc)
      frame_ms = std::atof(argv[++i]);
    else if (a == "--trace-every" && i + 1 < argc)
      trace_every = std::atoi(argv[++i]);
    else if (a == "--mn-decoder" && i + 1 < argc)
      legacy = std::string(argv[++i]) == "legacy";
    else if (a == "--placement" && i + 6 < argc)
      for (double &p : place)
        p = std::atof(argv[++i]);
    else if (a == "--eye-ms" && i + 1 < argc)
      eye_ms = std::atof(argv[++i]);
    else if (a == "--eye-trace")
      eye_trace = true;
    else if (a == "--puppet-male" && i + 6 < argc) {
      puppet = true;
      for (double &p : puppet_args)
        p = std::atof(argv[++i]);
    } else if (a == "--dump-eye-lattice" && i + 1 < argc)
      lattice_out = argv[++i];
    else if (a == "--photoreceptor-io" && i + 1 < argc) {
      const std::string v = argv[++i];
      if (v != "spike" && v != "graded") {
        std::cerr << "--photoreceptor-io: spike or graded, not " << v << std::endl;
        return 2;
      }
      pr_io = v == "graded" ? PhotoreceptorIo::graded : PhotoreceptorIo::spike;
    } else if (a == "--photon-noise" && i + 1 < argc)
      photon_noise = std::string(argv[++i]) != "off";
    else if (a == "--foot-adhesion" && i + 1 < argc)
      foot_adhesion = std::string(argv[++i]) != "off";
    else if (a == "--afferent-trains" && i + 1 < argc) {
      const std::string v = argv[++i];
      if (v != "phase" && v != "renewal") {
        std::cerr << "--afferent-trains: phase or renewal, not " << v << std::endl;
        return 2;
      }
      trains = v == "renewal" ? AfferentTrains::renewal : AfferentTrains::phase;
    } else if (a == "--afferent-seed" && i + 1 < argc)
      trains_seed = std::strtoull(argv[++i], nullptr, 10);
    else if (a == "--female-eye-lattice" && i + 1 < argc)
      eye_lattice[0] = argv[++i];
    else if (a == "--male-eye-lattice" && i + 1 < argc)
      eye_lattice[1] = argv[++i];
    else {
      std::cerr << "unknown or incomplete option " << a << std::endl;
      return 2;
    }
  }
  World w;
  w.legacy_decoder = legacy;
  w.eye_ms = eye_ms < 0.0 ? frame_ms : eye_ms;
  w.pr_io = pr_io;
  w.photon_noise = photon_noise;
  w.trains = trains;
  w.trains_seed = trains_seed;
  w.foot_cfg.adhesion = foot_adhesion;
  w.eye_lattice[0] = eye_lattice[0];
  w.eye_lattice[1] = eye_lattice[1];
  w.load(model);
  if (!lattice_out.empty())
    return dump_eye_lattice(w.m, lattice_out) ? 0 : 2;
  w.setup_fly(w.fly[0], "f_", false, argv[2]);
  w.setup_fly(w.fly[1], "m_", true, argv[3]);
  w.place(w.fly[0], place[0], place[1], place[2]);
  w.place(w.fly[1], place[3], place[4], place[5]);
  if (puppet) {
    w.puppet = true;
    w.puppet_from[0] = puppet_args[0];
    w.puppet_from[1] = puppet_args[1];
    w.puppet_to[0] = puppet_args[2];
    w.puppet_to[1] = puppet_args[3];
    w.puppet_t_ms[0] = puppet_args[4];
    w.puppet_t_ms[1] = puppet_args[5];
    w.puppet_yaw = place[5];
    w.puppet_z = w.d->qpos[w.fly[1].free_qpos + 2];
    std::cerr << "[world] VERIFICATION STIMULUS: male root moved from (" << puppet_args[0] << ", "
              << puppet_args[1] << ") to (" << puppet_args[2] << ", " << puppet_args[3] << ") between "
              << puppet_args[4] << " and " << puppet_args[5] << " ms" << std::endl;
    w.drive_puppet();
  }
  mj_forward(w.m, w.d);
  const int sub = std::max(1, static_cast<int>(std::lround(frame_ms / (w.m->opt.timestep * 1e3))));
  std::cerr << "[world] MN decoder: "
            << (legacy ? "legacy (600 ms trace, 3 spikes = full)"
                       : "per spike (full at 20 Hz power, 2x wingbeat steering, 100 Hz other)")
            << std::endl;
  std::cerr << "[world] timestep " << w.m->opt.timestep * 1e3 << " ms, " << sub
            << " physics steps per " << frame_ms << " ms frame, " << frames << " frames, nq "
            << w.m->nq << std::endl;

  std::ofstream trace(out_dir + "/physics_trace.jsonl");
  std::ofstream diag(out_dir + "/world_diag.jsonl");
  // Wing joints (stroke, deviation, pitch; left then right) of each fly in qpos: while a
  // fly beats its wings the trace also carries their pose at every physics step of the
  // frame ("wing_qpos"), so a renderer can integrate the beat over its shutter.
  std::array<std::array<int, 6>, 2> wing_qpos{};
  for (int f = 0; f < 2; ++f) {
    int n = 0;
    for (const char *side : {"lw_", "rw_"})
      for (const char *dof : {"stroke", "deviation", "pitch"})
        wing_qpos[f][n++] = w.fly[f].qadr[dof_index(std::string(side) + dof)];
  }
  trace << "{\"schema\":\"fly-pair-physics-v2\",\"model\":\"" << model << "\",\"nq\":" << w.m->nq
        << ",\"timestep_ms\":" << w.m->opt.timestep * 1e3 << ",\"frame_ms\":" << frame_ms
        << ",\"trace_every_frames\":" << trace_every << ",\"eye_ms\":" << w.eye_ms
        << ",\"photoreceptor_io\":\"" << (pr_io == PhotoreceptorIo::graded ? "graded" : "spike") << "\""
        << ",\"photon_noise\":" << (photon_noise ? "true" : "false")
        << ",\"afferent_trains\":\"" << (trains == AfferentTrains::renewal ? "renewal" : "phase") << "\""
        << ",\"afferent_dead_time_real_ms\":" << kAfferentDeadTimeMs << ",\"eye_lattice\":{";
  for (int f = 0; f < 2; ++f)
    trace << (f ? "," : "") << "\"" << (f ? "male" : "female") << "\":{\"source\":"
          << nlohmann::json(w.fly[f].lattice_source).dump() << ",\"ommatidia\":[" << w.fly[f].ommatidia[0]
          << "," << w.fly[f].ommatidia[1] << "]}";
  trace << "}"
        << ",\"puppet_male\":" << (puppet ? "true" : "false") << ",\"wing_qpos_index\":[";
  for (int f = 0; f < 2; ++f) {
    trace << (f ? ",[" : "[");
    for (int i = 0; i < 6; ++i)
      trace << (i ? "," : "") << wing_qpos[f][i];
    trace << "]";
  }
  trace << "]}\n";
  trace.precision(9);
  std::array<std::vector<double>, 2> wing_steps;
  // --eye-trace: per frame, each fly's ommatidia (of 721 per eye) whose axis meets the other
  // fly, and the pooled R1-6 luminance (0.5 (G + B), linear) of every kept ommatidium
  std::ofstream eyes;
  if (eye_trace) {
    eyes.open(out_dir + "/eye_trace.jsonl");
    eyes << "{\"schema\":\"fly-pair-eyes-v1\",\"eye_ms\":" << w.eye_ms << ",\"kept\":[";
    for (int f = 0; f < 2; ++f) {
      eyes << (f ? ",[" : "[");
      for (int s = 0; s < 2; ++s) {
        eyes << (s ? ",[" : "[");
        const auto &k = w.fly[f].eye.kept()[static_cast<std::size_t>(s)];
        for (std::size_t j = 0; j < k.size(); ++j)
          eyes << (j ? "," : "") << k[j];
        eyes << "]";
      }
      eyes << "]";
    }
    eyes << "]}\n";
    eyes.precision(5);
  }
  auto write_eyes = [&](long k) {
    if (!eye_trace)
      return;
    eyes << "{\"frame\":" << k << ",\"time_s\":" << w.now_ms * 1e-3 << ",\"other\":[";
    for (int f = 0; f < 2; ++f)
      eyes << (f ? "," : "") << "[" << w.fly[f].eye.last_other(0) << "," << w.fly[f].eye.last_other(1) << "]";
    eyes << "],\"r16\":[";
    for (int f = 0; f < 2; ++f) {
      eyes << (f ? ",[" : "[");
      for (int s = 0; s < 2; ++s) {
        eyes << (s ? ",[" : "[");
        const auto &kk = w.fly[f].eye.kept()[static_cast<std::size_t>(s)];
        const float *rgb = w.fly[f].eye.active() ? w.fly[f].eye.rgb(s) : nullptr;
        for (std::size_t j = 0; j < kk.size() && rgb; ++j)
          eyes << (j ? "," : "") << 0.5f * (rgb[3 * kk[j] + 1] + rgb[3 * kk[j] + 2]);
        eyes << "]";
      }
      eyes << "]";
    }
    eyes << "]}\n";
  };
  auto write_trace = [&](long k) {
    trace << "{\"frame\":" << k << ",\"time_s\":" << w.now_ms * 1e-3 << ",\"qpos\":[";
    for (int i = 0; i < w.m->nq; ++i)
      trace << (i ? "," : "") << w.d->qpos[i];
    trace << "]";
    // per fly: wings beating, and which legs (bit per leg, lf lm lh rf rm rh order of
    // the senses) touch anything
    trace << ",\"flying\":[" << w.fly[0].wings.flying() << "," << w.fly[1].wings.flying()
          << "],\"thorax_beat\":[" << w.fly[0].wings.thorax_beat() << "," << w.fly[1].wings.thorax_beat()
          << "],\"ifm_a\":[" << w.fly[0].wings.power() << "," << w.fly[1].wings.power()
          << "],\"wing_ext\":[[" << w.fly[0].wings.extension(false) << "," << w.fly[0].wings.extension(true)
          << "],[" << w.fly[1].wings.extension(false) << "," << w.fly[1].wings.extension(true)
          << "]],\"legs\":[";
    for (int f = 0; f < 2; ++f) {
      int mask = 0;
      for (std::size_t leg = 0; leg < w.fly[f].in.leg_contact.size(); ++leg)
        for (bool b : w.fly[f].in.leg_contact[leg])
          if (b)
            mask |= 1 << leg;
      trace << (f ? "," : "") << mask;
    }
    trace << "]";
    // holding force of each foot (lf lm lh rf rm rh) in body weights
    trace << ",\"feet_bw\":[";
    for (int f = 0; f < 2; ++f) {
      const double weight = body_weight_model_n(w.fly[f].male);
      trace << (f ? ",[" : "[");
      for (std::size_t i = 0; i < 6; ++i)
        trace << (i ? "," : "") << std::round(1e3 * w.fly[f].feet.feet()[i].force / weight) * 1e-3;
      trace << "]";
    }
    trace << "]";
    if (!wing_steps[0].empty() || !wing_steps[1].empty()) {
      trace << ",\"wing_qpos\":[";
      for (int f = 0; f < 2; ++f) {
        trace << (f ? ",[" : "[");
        for (std::size_t i = 0; i < wing_steps[f].size(); ++i)
          trace << (i ? "," : "") << wing_steps[f][i];
        trace << "]";
      }
      trace << "]";
    }
    trace << "}\n";
  };
  const std::size_t ns[2] = {w.fly[0].sens_labels.size(), w.fly[1].sens_labels.size()};
  const std::size_t no[2] = {w.fly[0].out_labels.size(), w.fly[1].out_labels.size()};
  std::vector<unsigned char> out_buf(no[0] + no[1]), sens_buf(ns[0] + ns[1]);
  // initial senses: one physics step's worth of transduction from rest
  for (int k = 0; k < 2; ++k)
    w.gather(w.fly[k], w.fly[1 - k], w.m->opt.timestep * 1e3);
  write_trace(0);
  write_eyes(0);
  for (long k = 0; k < frames; ++k) {
    for (int f = 0; f < 2; ++f) {
      w.fly[f].senses.take(w.fly[f].frame);
      for (std::size_t c = 0; c < w.fly[f].frame.size(); ++c)
        if (!w.fly[f].senses.graded_channel(c))
          w.fly[f].sense_spikes += w.fly[f].frame[c];
      std::copy(w.fly[f].frame.begin(), w.fly[f].frame.end(),
                sens_buf.begin() + (f == 0 ? 0 : static_cast<long>(ns[0])));
    }
    if (!write_exact(1, sens_buf.data(), sens_buf.size()))
      break;
    if (!read_exact(0, out_buf.data(), out_buf.size()))
      break;
    for (int f = 0; f < 2; ++f) {
      const std::size_t base = f == 0 ? 0 : no[0];
      for (std::size_t o = 0; o < no[f]; ++o)
        if (out_buf[base + o]) {
          w.fly[f].drive.spike(o, w.now_ms);
          w.fly[f].rate_drive.spike(o, w.now_ms);
          w.fly[f].legs.spike(o);  // slow units: Wilson coupling (NM_FLY_SLOW_EC)
          ++w.fly[f].out_spikes;
        }
    }
    wing_steps[0].clear();
    wing_steps[1].clear();
    for (int s = 0; s < sub; ++s) {
      w.step();
      for (int f = 0; f < 2; ++f)
        if (w.fly[f].wings.flying() || w.fly[f].wings.vibrating())
          for (int i : wing_qpos[f])
            wing_steps[f].push_back(w.d->qpos[i]);
    }
    if ((k + 1) % trace_every == 0)
      write_trace(k + 1);
    write_eyes(k + 1);
    if ((k + 1) % 250 == 0) {
      diag << "{\"frame\":" << k + 1 << ",\"time_s\":" << w.now_ms * 1e-3 << ",\"ncon\":" << w.d->ncon;
      for (int f = 0; f < 2; ++f) {
        const Fly &fl = w.fly[f];
        const mjtNum *p = w.d->xpos + 3 * fl.root;
        const mjtNum *r = w.d->xmat + 9 * fl.root;
        double tq = 0.0;
        for (double t : fl.torque)
          tq += std::fabs(t);
        int legc = 0;
        for (const auto &leg : fl.in.leg_contact)
          for (bool b : leg)
            legc += b;
        diag << ",\"" << (f ? "male" : "female") << "\":{\"pos\":[" << p[0] << "," << p[1] << "," << p[2]
             << "],\"up_z\":" << r[8] << ",\"out_spikes\":" << fl.out_spikes
             << ",\"sense_spikes\":" << fl.sense_spikes << ",\"mean_exc\":"
             << (fl.exc_n ? fl.exc_sum / static_cast<double>(fl.exc_n) : 0.0)
             << ",\"abs_torque\":" << tq << ",\"leg_contacts\":" << legc
             << ",\"lobe\":[" << fl.in.lobe_contact[0] << "," << fl.in.lobe_contact[1] << "]"
             << ",\"flying\":" << fl.wings.flying() << ",\"pump\":" << fl.in.pump
             << ",\"touch_other_steps\":" << fl.touch_other_steps
             << ",\"feet\":" << feet_json(fl) << ",\"tarsal_taste_other_steps\":" << fl.tarsal_taste_other_steps
             << ",\"lobe_taste_other_steps\":" << fl.lobe_taste_other_steps
             << ",\"eye\":{\"frames\":" << fl.eye.frames() << ",\"ms_per_frame\":"
             << (fl.eye.frames() ? fl.eye.ms() / static_cast<double>(fl.eye.frames()) : 0.0)
             << ",\"rays_per_frame\":"
             << (fl.eye.frames() ? static_cast<double>(fl.eye.rays()) / static_cast<double>(fl.eye.frames()) : 0.0)
             << ",\"frames_seeing_other\":[" << fl.eye.frames_seeing_other(0) << ","
             << fl.eye.frames_seeing_other(1) << "],\"other_ommatidia_mean\":[" << fl.eye.other_mean(0)
             << "," << fl.eye.other_mean(1) << "],\"other_ommatidia_max\":[" << fl.eye.other_max(0) << ","
             << fl.eye.other_max(1) << "]}"
             << HearingDiag{fl} << "}";
      }
      diag << "}\n";
      diag.flush();
      trace.flush();
      for (auto &fl : w.fly) {
        fl.exc_sum = 0.0;
        fl.exc_n = 0;
      }
    }
    for (double v : {w.d->qpos[w.fly[0].free_qpos + 2], w.d->qpos[w.fly[1].free_qpos + 2]})
      if (!std::isfinite(v)) {
        std::cerr << "[world] non-finite state at frame " << k << std::endl;
        return 3;
      }
  }
  std::cerr << "[world] done at " << w.now_ms * 1e-3 << " s" << std::endl;
  for (const Fly &fl : w.fly)
    if (fl.eye.active())
      std::cerr << "[world] " << fl.prefix << " eyes: " << fl.eye.frames() << " frames, "
                << (fl.eye.frames() ? fl.eye.ms() / static_cast<double>(fl.eye.frames()) : 0.0)
                << " ms and "
                << (fl.eye.frames() ? static_cast<double>(fl.eye.rays()) / static_cast<double>(fl.eye.frames()) : 0.0)
                << " rays per frame; frames seeing the other fly L " << fl.eye.frames_seeing_other(0)
                << " R " << fl.eye.frames_seeing_other(1) << "; its ommatidia mean L "
                << fl.eye.other_mean(0) << " R " << fl.eye.other_mean(1) << ", max L " << fl.eye.other_max(0)
                << " R " << fl.eye.other_max(1) << std::endl;
  mj_deleteData(w.d);
  mj_deleteModel(w.m);
  return 0;
}
#endif  // FLY_PAIR_WORLD_LIBRARY
