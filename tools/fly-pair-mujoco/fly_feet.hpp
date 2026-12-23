// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// The fly's feet: attachment of the six pretarsi (two pulvilli and two claws each) to
// whatever they stand on, floor, wall or ceiling.
//
// Physics. Every foot is a contact sphere on its own body (<leg>_pretarsus) with a MuJoCo
// <adhesion> actuator (sim/mujoco/drosophila_melanogaster/*.xml, tools/drosophila-body
// mjcf_out.rs), as in flybody and NeuroMechFly: the attachment force F pulls the pad along
// the contact normal, the contact answers with the load plus F, and the foot comes off when
// the pull on it exceeds F. Unlike those two models, no gait or policy switches F: it
// follows from the contact and from the claw flexor's motor neurons (below).
//
// Magnitude. No pull-off force of an adult Drosophila was found. The reference is another
// brachyceran fly with the same feet (two setose pulvilli and two claws per leg),
// Bactrocera oleae (Rebora et al. 2020, Insects 11:189, doi:10.3390/insects11030189,
// section 3.3, text; methods 2.6): mated females 10-15 days old, wings waxed together, a
// human hair waxed to the thorax and tied to a FORT-10 load cell; the substrate, plain
// glass (the control each fly was tested on before and after the olive fruits), moved by
// a micromanipulator at 200 um/s along the surface (friction) or away from it (pull-off);
// the peak of the force-time curve over the fly's own weight ("safety factor"), n = 15:
// pull-off 39.7 +- 2.0 and friction 133.4 +- 9.7 at the start (35.9 +- 2.5 and 162.3 +-
// 20.2 at the end, not significantly different). So the shear-to-normal ratio is 3.36 and,
// shared evenly over six feet (an assumption: the whole fly was pulled, its feet were not
// measured one by one), one foot holds 6.6 body weights; a fly hanging on three feet still
// has about 20. Smaller flies need more acceleration to detach (Gorb et al. 2001, J Exp Biol
// 204:1421, doi:10.1242/jeb.204.8.1421) and weight-specific adhesion falls with size at
// isometric pad area (Labonte and Federle 2015, doi:10.1098/rstb.2014.0027), so this is the
// low side for a ~1 mg fly.
//
// Scale. The model is S = 8 times the fly in length at the real density, so its mass and
// weight are S^3 times the fly's, and every force in it (muscle force, aerodynamics) is
// Froude-scaled by S^3. Real adhesion follows pad area (S^2), so a fly really grown S times
// would hold S times worse for its weight. The model is the real fly in dynamic similarity,
// not a giant one: with F_model = S^3 F_real, F_model / (m_model g) = F_real / (m_real g).
// Hence F_foot = 6.6 m_model g, whatever S. The actuator's gain is that force, and its
// control is a pure number. Times are real-fly times times sqrt(S) (time_stretch).
//
// Control (no stick/unstick schedule, no command):
//   shear    adhesion is shear-sensitive, as in every climbing animal measured: pulling a pad
//            towards the body attaches it, pushing it away or releasing the pull detaches it
//            (Federle and Labonte 2019, PMID 31495309, doi:10.1098/rstb.2019.0199; hairy
//            and smooth pads alike, Bullock et al. 2008, PMID 18840668, doi:10.1242/
//            jeb.020941). The holding force is the linear law of single stick insect pads
//            peeled off glass at different angles and shear forces (Labonte and Federle
//            2016, PMID 27605165, doi:10.1098/rsif.2016.0373, n = 11): adhesion = 0.47 x
//            the friction force + 0.53 mN, which explained about 95 % of the variation. The
//            friction force here is the pad's shear towards the leg's coxa (pushing away
//            counts as none). The shear-free term is stick insect (smooth pad) data scaled
//            by weight: 0.53 mN of a 618 mg insect is 0.087 of its weight, taken per foot of
//            the fly at full contact. That is conservative for a fly: pad area scales with
//            L^2 and weight with L^3, so a smaller insect has more adhesion per unit weight
//            (Labonte and Federle 2015, PMID 25533088, doi:10.1098/rstb.2014.0027); no fly
//            value was found. The transfer is kept at x1, the lower bound: pad area
//            scaling with L^2 from a 618 mg insect to a fly of about 1 mg would allow up to
//            x8.5 ((618)^(1/3)), so the range is x1-8.5 and 0.087 is its conservative end.
//            Hairy pads such as the fly's are at least as direction-dependent as smooth ones
//            (Bullock et al. 2008). So a foot comes off when the pull on it points more than
//            about 25 degrees (atan 0.47) from the surface, the 'critical detachment angle'
//            of about 30 degrees measured for those pads and for gecko setae, and the force
//            needs no peel rule of its own. Six pads at zero shear hold about 0.5 bw with
//            the claw flexors in tetanus and 0.08 bw with none: a limp fly falls off a
//            ceiling, as it should; a hanging insect pulls its legs towards its body.
//   area     the law is capped by the pad's contact area: a passive part with no muscle at
//            all, rising to the whole pad as the long tendon muscle (claw flexor) pulls the
//            unguitractor, flexes the claws and presses the pulvilli on the substrate
//            (Niederegger and Gorb 2003, PMID 12804721, doi:10.1016/s0022-1910(03)00048-9),
//            with the activation of that leg's own LTM motor neurons. The shear-free part
//            (0.087 bw) scales with the area too.
//            The passive part (4b) is derived from the ant arolium (Federle and Endlein
//            2004, PMID 18089023, doi:10.1016/j.asd.2003.11.001); fly data are qualitative
//            only. Weaver ants walking upside down used about 14 % of their pads' greatest
//            contact area (passive_fraction 0.14). Loaded with about 6 body weights they used
//            about 60 %, and with the claw flexion corrected for, the area still differed
//            2.1-fold: pads unfold passively when the leg pulls them towards the body
//            (Federle et al. 2001, PMID 11353847, doi:10.1073/pnas.111139298). So the passive
//            part rises with the pad's shear towards the body, from 0.14 to 2.1 x 0.14 at
//            unfold_ref_bw per pad, linearly, and no further. unfold_ref_bw is the ants' 7
//            body weights (their own and the load) shared by a tripod of three stance pads
//            (derived; the abstract gives neither the stance count nor the load per pad).
//            Flies' pulvilli are pressed and shifted towards the body as they make contact
//            (Niederegger et al. 2002, PMID 11913814, doi:10.1007/s00359-001-0265-7), the
//            qualitative fly evidence. Earlier the passive part was a flat 0.15 (an
//            estimate: 1 body weight per foot, flybody's claw adhesion at full control).
//   contact  the area is built only while the pad is pressed on the surface, with the
//            attachment time constant, and is lost over the same time constant once the pad
//            is off it; the shear the law reads follows with the same time constant (no
//            step in the force: a jump of several body weights on a foot a thousandth of the
//            fly's mass shakes the whole stance).
//   release  LTM relaxation lowers the cap, and the leg releases the pull or pushes the pad
//            away: Niederegger and Gorb 2003 saw flies detach pulvilli by pulling, shifting,
//            twisting and lifting, only lifting needing the claws. Twisting (turning about
//            the normal) is not modelled.
//   tension  the pads' friction is held while they are pulled: adhesive pads do not follow
//            Coulomb friction on the net normal force; their friction scales with contact
//            area and shear stress, with a strong static part (ant pads, Federle et al. 2004,
//            PMID 14638834, doi:10.1242/jeb.00716), and they hold shear while pulled off at an
//            angle (Labonte and Federle 2016). So a pad holds exactly shear_ratio x F plus the
//            Coulomb friction of any compressive load, whatever the tensile pull; shear_ratio
//            3.36 is derived from Rebora et al. 2020 (friction 133.4 over pull-off 39.7 body
//            weights on glass, above). MuJoCo has one coefficient on the net normal force, so
//            the pad's coefficient is that capacity over the net normal, at most
//            kTensileMuCap: under a pull of more than 1 - 3.36 / kTensileMuCap (72 %) of F the
//            pad holds less shear than the law (never more); a net normal near zero takes the
//            cap. The first time a run reaches the cap, FlyFeet says so on stderr.
//   tendon   the claw flexor's tendon pulls the pretarsus towards the TaTa joint: the model
//            pretarsus slides on its distal tarsus (<leg>_utr) and <leg>_ltm_pull applies the
//            long tendon muscle's own tension, its TiTa torque over its moment arm (the gear,
//            tools/drosophila-body mjcf_out.rs), so the muscle has one strength. With the pad
//            held on the surface the pull is the pad's shear towards the body: the claw
//            flexor retracts the unguitractor and moves the pads (Federle et al. 2001, PMID
//            11353847, doi:10.1073/pnas.111139298; fly legs: Niederegger and Gorb 2003, who
//            pulled the claw flexor tendon; the tarsal chain bends on pull to the tendon,
//            Frantsevich and Gorb 2004, PMID 18089024, doi:10.1016/j.asd.2003.10.003), and the
//            pads' shift towards the body as they make contact was seen in Calliphora
//            (Niederegger et al. 2002, PMID 11913814, doi:10.1007/s00359-001-0265-7).
//            The slide's travel limits have a 0.25 ms (model) time constant, four arena
//            steps: a numerical-stability setting, not a biological value (at two steps the
//            limit rang and the body chattered above 50 Hz; mjcf_out.rs UTR_LIMIT_TIMECONST);
//            the pretarsus then runs past its 10 um travel by a median 0.5-0.6 um real, at
//            most about 2 um.
//   The earlier law (FootConfig::shear_sensitive false) attached kPassiveFraction whatever
//   the shear and peeled by tilt (kPeelDeg, 30 degrees, an estimate with no source: the
//   30 degrees in the literature is the angle of the pull, above).
//   claws    on rough surfaces the claw tips interlock (Dai et al. 2002, doi:10.1242/
//            jeb.205.16.2479), only while the LTM flexes them; on smooth ones they do
//            nothing (Drosophila without working pulvilli walk on their claws and cannot
//            climb smooth walls: Huesken et al. 2015, doi:10.1242/jeb.108332). Their
//            holding force is taken equal to the pads' (an estimate). Claws hook only on
//            the surface the foot stands on, and engage and let go with the attachment
//            time constant.
// The surface decides how much of each works (`Grip`, model text "nmfoot:<body or geom>").

#include <mujoco/mujoco.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "fly_body.hpp"
#include "fly_muscles.hpp"

namespace nm_fly_feet {

using nm_webots::fly::FlyLegMuscles;
using nm_webots::fly::FlyMotorMap;
using nm_webots::fly::kLegPrefix;
using nm_webots::fly::time_stretch;

struct FootConfig {
  double passive_fraction = 0.14;  // of the pad's full contact, without the LTM or a pull
                                   // (ants inverted, Federle and Endlein 2004)
  double unfold_gain = 2.1;        // passive area at unfold_ref_bw over passive_fraction
                                   // (same; 1: no passive unfolding, the earlier law)
  double unfold_ref_bw = 7.0 / 3.0;  // shear towards the body for the full unfolding, bw per
                                     // pad (derived: 7 bw over a tripod)
  double attach_ms = 5.0;          // real ms, contact area growth under load (estimate)
  double peel_deg = 30.0;          // rotation on the substrate that peels the pad (estimate)
  double reseat_ms = 100.0;        // real ms, the pad re-seats at a held angle (estimate)
  double shear_ratio = 3.36;       // shear over normal holding force (Rebora et al. 2020)
  double friction = 1.0;           // Coulomb friction of the load itself (as without pads)
  bool adhesion = true;            // false: control condition, friction only
  bool band_falloff = true;        // the pull falls to zero across the attachment band
  bool band_from_contact = true;   // the band starts at MuJoCo's contact (false: geometric)
  bool shear_sensitive = true;     // false: the earlier law (passive area, tilt peel)
  double shear_slope = 0.47;       // adhesion per proximal shear (Labonte and Federle 2016)
  double shear_free_bw = 0.087;    // adhesion without shear, bw per foot, full contact (same)
  // The pad's shear capacity shear_ratio x F plus friction x load, held whatever the tensile
  // pull, by a per-step coefficient on the net contact normal of at most this value (0: the
  // coefficient on the net normal alone, the earlier behaviour).
  double tensile_mu_cap = 12.0;  // kTensileMuCap
  bool ltm_tendon = true;        // the claw flexor's pull on the pretarsus (false: none)
};

// The largest friction coefficient a pad gets (FootConfig::tensile_mu_cap's default): the law
// holds exactly down to a net normal of 3.36 / 12 = 28 % of F.
inline constexpr double kTensileMuCap = 12.0;

// The adhesion actuator's gain in body weights: Rebora et al. 2020's 39.7 over six feet
// (tools/drosophila-body FOOT_PULL_OFF_BW).
inline constexpr double kFootFullBw = 39.7 / 6.0;

// How much of the pads' and the claws' holding force a surface allows (0..1). Smooth, clean
// surfaces: pads 1, claws 0. The values of the arena are estimates in the measured order:
// pads hold less on rough, waxy and wet surfaces, claws only where asperities exceed the
// claw tip.
struct Grip {
  float pad = 1.0f;
  float claw = 0.0f;
};

inline bool parse_grip(const std::string &data, Grip *g) {
  return std::sscanf(data.c_str(), " pad=%f claw=%f", &g->pad, &g->claw) == 2 && g->pad >= 0.0f &&
         g->pad <= 1.0f && g->claw >= 0.0f && g->claw <= 1.0f;
}

// Grip of every geom: "nmfoot:<name>" of the geom, else of its nearest tagged ancestor
// body, else the default.
class GripMap {
 public:
  void configure(const mjModel *m) {
    grip_.assign(static_cast<std::size_t>(m->ngeom), Grip{});
    std::vector<int> depth(static_cast<std::size_t>(m->ngeom), 1 << 30);
    for (int t = 0; t < m->ntext; ++t) {
      const char *name = m->names + m->name_textadr[t];
      if (std::strncmp(name, "nmfoot:", 7) != 0)
        continue;
      Grip g;
      const std::string data(m->text_data + m->text_adr[t], static_cast<std::size_t>(m->text_size[t]));
      const int geom = mj_name2id(m, mjOBJ_GEOM, name + 7);
      const int body = mj_name2id(m, mjOBJ_BODY, name + 7);
      if (!parse_grip(data, &g) || (geom < 0 && body < 0)) {
        std::fprintf(stderr, "[feet] ignored %s = %s\n", name, data.c_str());
        continue;
      }
      if (geom >= 0) {
        grip_[static_cast<std::size_t>(geom)] = g;
        depth[static_cast<std::size_t>(geom)] = -1;
        continue;
      }
      for (int i = 0; i < m->ngeom; ++i) {
        int up = 0, b = m->geom_bodyid[i];
        while (b > 0 && b != body) {
          b = m->body_parentid[b];
          ++up;
        }
        if (b == body && up < depth[static_cast<std::size_t>(i)]) {
          grip_[static_cast<std::size_t>(i)] = g;
          depth[static_cast<std::size_t>(i)] = up;
        }
      }
    }
  }
  const Grip &of(int geom) const { return grip_[static_cast<std::size_t>(geom)]; }

 private:
  std::vector<Grip> grip_;
};

class FlyFeet {
 public:
  struct Foot {
    int geom = -1, body = -1, act = -1;
    int coxa = -1;         // the leg's coxa body: "towards the body" points at it
    int pull = -1;         // the claw flexor's pull on the pretarsus (actuator; -1: none)
    std::vector<int> ltm;  // network outputs of this leg's long tendon muscle
    int pool = 0;          // motor neurons sharing the muscle (at least ltm.size())
    // state
    double contact = 0.0;               // attached fraction of the pads, 0..1
    double claw = 0.0;                  // claw engagement, 0..1 (follows the LTM on a surface)
    double peel_held = 1.0;             // peel factor, smoothed with the attachment time
    bool seated = false;                // the pad has a seat (contact or claw hold left)
    std::array<double, 3> seat{};       // surface normal in the pretarsus frame at the seat
    // last step's readings
    bool touching = false;
    double flex = 0.0;    // LTM activation, 0..1
    double peel = 1.0;    // 1 = flat, 0 = peeled (instantaneous tilt)
    double force = 0.0;   // holding force F, model N (0 off the surface)
    double applied = 0.0; // the pull applied this step: F, less across the band, model N
    double load = 0.0;    // contact normal force less F: the load, model N (< 0: pulled)
    double shear = 0.0;   // shear of the pad on the surface towards the coxa, model N (< 0: away)
    double shear_held = 0.0;     // its positive part, smoothed with the attachment time
    std::array<double, 3> prox{};  // unit vector in the surface towards the coxa (world)
    double tendon = 0.0;   // the long tendon muscle's TiTa torque, model N m (the pull's control)
    long capped = 0;       // steps on which its friction took the cap (kTensileMuCap)
  };

  // Finds the six feet of one fly; false when the model has none (feet without adhesion).
  bool configure(const mjModel *m, const std::string &prefix, const FlyMotorMap &map,
                 const FootConfig &cfg = {}) {
    cfg_ = cfg;
    active_ = true;
    for (int leg = 0; leg < 6; ++leg) {
      Foot &f = feet_[static_cast<std::size_t>(leg)];
      f = Foot{};
      const std::string p = prefix + kLegPrefix[leg];
      f.geom = mj_name2id(m, mjOBJ_GEOM, (p + "_pad").c_str());
      f.body = mj_name2id(m, mjOBJ_BODY, (p + "_pretarsus").c_str());
      f.act = mj_name2id(m, mjOBJ_ACTUATOR, (p + "_adhesion").c_str());
      f.coxa = mj_name2id(m, mjOBJ_BODY, (p + "_coxa").c_str());
      f.pull = mj_name2id(m, mjOBJ_ACTUATOR, (p + "_ltm_pull").c_str());
      if (f.geom < 0 || f.body < 0 || f.act < 0 || f.coxa < 0)
        active_ = false;
    }
    cap_hits_ = 0;
    cap_reported_ = false;
    if (!active_)
      return false;
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      const auto &spec = map.outputs[o];
      if (spec.effector != nm_webots::fly::Effector::leg_muscle ||
          spec.peripheral_target != "long_tendon_muscle")
        continue;
      const int leg = static_cast<int>(spec.leg);
      if (leg < 0 || leg >= 6)
        continue;
      Foot &f = feet_[static_cast<std::size_t>(leg)];
      f.ltm.push_back(static_cast<int>(o));
      f.pool = std::max(f.pool, spec.pool);
    }
    for (Foot &f : feet_)
      f.pool = std::max<int>(f.pool, static_cast<int>(f.ltm.size()));
    return true;
  }

  bool active() const { return active_; }
  // how many pad steps took the friction cap (kTensileMuCap) since configure()
  long cap_hits() const { return cap_hits_; }
  const std::array<Foot, 6> &feet() const { return feet_; }
  std::array<Foot, 6> &feet() { return feet_; }
  FootConfig &config() { return cfg_; }

  // One physics step of dt_model_ms, from the contacts of the last mj_step: sets the
  // adhesion controls and the pads' friction for the next one.
  void step(mjModel *m, mjData *d, const GripMap &grips, const FlyLegMuscles &legs, double dt_model_ms) {
    if (!active_)
      return;
    std::array<double, 6> normal{};
    std::array<Grip, 6> grip{};
    std::array<int, 6> best{};
    std::array<std::array<double, 3>, 6> out{};  // surface normal at the pad, out of the surface
    std::array<std::array<double, 3>, 6> rub{};  // tangential force of the surface on the pad (world)
    best.fill(-1);
    std::array<bool, 6> pressed{};
    for (int c = 0; c < d->ncon; ++c) {
      const mjContact &con = d->contact[c];
      for (int side = 0; side < 2; ++side) {
        const int g = con.geom[side];
        if (g < 0)
          continue;
        for (std::size_t i = 0; i < feet_.size(); ++i) {
          if (feet_[i].geom != g)
            continue;
          if (best[i] < 0 || con.dist < d->contact[best[i]].dist) {
            best[i] = c;
            grip[i] = grips.of(con.geom[1 - side]);
            // the frame's normal points from geom[0] to geom[1]
            const double sgn = side == 0 ? -1.0 : 1.0;
            for (int k = 0; k < 3; ++k)
              out[i][static_cast<std::size_t>(k)] = sgn * con.frame[k];
          }
          if (con.efc_address >= 0) {
            mjtNum f[6];
            mj_contactForce(m, d, c, f);
            normal[i] += f[0];
            pressed[i] = pressed[i] || f[0] > 0.0;
            // f acts on geom[1] in the contact frame (rows: normal, two tangents)
            const double sgn = side == 0 ? -1.0 : 1.0;
            for (int k = 0; k < 3; ++k)
              rub[i][static_cast<std::size_t>(k)] += sgn * (f[1] * con.frame[3 + k] + f[2] * con.frame[6 + k]);
          }
        }
      }
    }
    const double real_ms = dt_model_ms / time_stretch();
    const double ramp = 1.0 - std::exp(-real_ms / cfg_.attach_ms);
    for (std::size_t i = 0; i < feet_.size(); ++i) {
      Foot &f = feet_[i];
      f.flex = 0.0;
      for (int o : f.ltm)
        f.flex += legs.activation(static_cast<std::size_t>(o));
      f.flex = f.pool > 0 ? std::clamp(f.flex / f.pool, 0.0, 1.0) : 0.0;
      // the claw flexor's tendon: its TiTa torque (the same MNs' direct drive) is the
      // pull's control; the actuator's gear turns it into the tendon's tension
      f.tendon = 0.0;
      if (f.pull >= 0) {
        for (const auto &dm : legs.direct())
          if (std::find(f.ltm.begin(), f.ltm.end(), dm.output) != f.ltm.end())
            f.tendon += std::fabs(dm.per_unit) * legs.activation(static_cast<std::size_t>(dm.output));
        const double *range = m->actuator_ctrlrange + 2 * f.pull;
        d->ctrl[f.pull] = cfg_.ltm_tendon ? std::clamp(f.tendon, range[0], range[1]) : 0.0;
      }
      const double before = f.applied;
      const double full = m->actuator_gainprm[mjNGAIN * f.act];
      f.touching = best[i] >= 0;
      if (!f.touching) {
        // off the surface: the pads' contact and the claws' hold go with the attachment
        // time constant (the adhesion acts on contacts only, so nothing pulls meanwhile)
        f.contact -= f.contact * ramp;
        f.claw -= f.claw * ramp;
        f.shear_held -= f.shear_held * ramp;
        if (f.contact < 1e-3 && f.claw < 1e-3)
          f.seated = false;
        f.peel = 1.0;
        f.force = f.load = f.applied = f.shear = 0.0;
      } else {
        const mjtNum *xm = d->xmat + 9 * f.body;  // pretarsus frame, row major
        const auto &n = out[i];
        if (!f.seated) {
          for (int k = 0; k < 3; ++k)
            f.seat[static_cast<std::size_t>(k)] = xm[k] * n[0] + xm[3 + k] * n[1] + xm[6 + k] * n[2];
          f.seated = true;
          f.peel_held = 1.0;
        }
        // the passive area unfolds with the pull towards the body (4b: the shear held up to
        // the last step), then the LTM flexes the claws and presses the rest of the pad
        double passive = cfg_.passive_fraction;
        if (cfg_.unfold_gain > 1.0 && cfg_.unfold_ref_bw > 0.0 && full > 0.0) {
          const double ref = cfg_.unfold_ref_bw * full / kFootFullBw;
          passive *= 1.0 + (cfg_.unfold_gain - 1.0) * std::min(1.0, f.shear_held / ref);
        }
        passive = std::min(1.0, passive);
        const double target = passive + (1.0 - passive) * f.flex;
        if (target < f.contact || pressed[i])
          f.contact += (target - f.contact) * ramp;
        f.claw += (f.flex - f.claw) * ramp;
        f.load = normal[i] - before;
        // towards the body: from the contact to the coxa, in the surface
        const mjtNum *at = d->contact[best[i]].pos;
        const mjtNum *cx = d->xpos + 3 * f.coxa;
        std::array<double, 3> to{cx[0] - at[0], cx[1] - at[1], cx[2] - at[2]};
        const double up = to[0] * n[0] + to[1] * n[1] + to[2] * n[2];
        double len = 0.0;
        for (std::size_t k = 0; k < 3; ++k) {
          to[k] -= up * n[k];
          len += to[k] * to[k];
        }
        len = std::sqrt(len);
        for (std::size_t k = 0; k < 3; ++k)
          f.prox[k] = len > 1e-12 ? to[k] / len : 0.0;
        // the pad pulled towards the body rubs on the surface towards it; the surface's
        // friction on the pad points away from the body
        f.shear = -(rub[i][0] * f.prox[0] + rub[i][1] * f.prox[1] + rub[i][2] * f.prox[2]);
        f.shear_held += (std::max(0.0, f.shear) - f.shear_held) * ramp;
        double pad = 0.0;
        if (cfg_.shear_sensitive) {
          f.peel = f.peel_held = 1.0;
          const double free = cfg_.shear_free_bw / kFootFullBw * full;
          pad = std::min(f.contact * full, f.contact * free + cfg_.shear_slope * f.shear_held);
        } else {
          f.peel = peel(f, xm, n, real_ms);
          f.peel_held += (f.peel - f.peel_held) * ramp;
          pad = f.contact * f.peel_held * full;
        }
        f.force = cfg_.adhesion ? pad * grip[i].pad + f.claw * grip[i].claw * full : 0.0;
        // MuJoCo's adhesion pulls with the whole F anywhere it detects the contact and with
        // nothing beyond it: a step of several body weights on a foot of 1/2000 of the fly's
        // mass whenever the pad crosses the band's edge. Here the pull falls smoothly from F
        // on the surface to zero at the band's edge, as a stretched liquid bridge would
        // (the holding force F, the peak, is unchanged). The surface is where MuJoCo's
        // contact acts: the margin inflates the pad (a contact pushes at dist < margin, its
        // includemargin) and the gap is the reach beyond it (contacts are detected out to
        // margin + gap). Measured from the geometric surface instead (band_from_contact
        // false, the earlier code), a pad resting on its contact (dist = margin) got no pull.
        double band = 1.0;
        const double margin = m->geom_margin[f.geom], gap = m->geom_gap[f.geom];
        const double dist = d->contact[best[i]].dist;
        if (cfg_.band_falloff && cfg_.band_from_contact && gap > 0.0) {
          const double x = std::clamp(1.0 - (dist - d->contact[best[i]].includemargin) / gap, 0.0, 1.0);
          band = x * x * (3.0 - 2.0 * x);
        } else if (cfg_.band_falloff && !cfg_.band_from_contact && margin > 0.0) {
          const double x = std::clamp(1.0 - dist / margin, 0.0, 1.0);
          band = x * x * (3.0 - 2.0 * x);
        }
        f.applied = f.force * band;
      }
      d->ctrl[f.act] = full > 0.0 ? f.applied / full : 0.0;
      // Shear: the load rubs with the Coulomb coefficient, the attachment force holds
      // shear_ratio times itself. MuJoCo has one coefficient per contact on the whole normal
      // force (load + F), so the pad's coefficient is their mean, weighted by force.
      const double load = std::max(0.0, f.load);
      double mu = f.applied > 0.0
                      ? (cfg_.friction * load + cfg_.shear_ratio * f.applied) / (load + f.applied)
                      : cfg_.friction;
      if (cfg_.tensile_mu_cap > 0.0 && f.applied > 0.0 && f.load < 0.0) {
        // pulled: the net normal (applied + load) is less than F, and the capacity
        // shear_ratio x F is held on it; near zero or below, the cap (no division)
        const double net = f.applied + f.load;
        const double want = cfg_.shear_ratio * f.applied;
        const bool capped = net * cfg_.tensile_mu_cap <= want;
        mu = capped ? cfg_.tensile_mu_cap : want / net;
        if (capped) {
          ++cap_hits_;
          ++f.capped;
          if (!cap_reported_) {
            cap_reported_ = true;
            std::fprintf(stderr,
                         "[feet] pad friction capped at %g (foot %zu: pull %.0f %% of its holding force); "
                         "the pad holds less shear than the law until the pull eases\n",
                         cfg_.tensile_mu_cap, i, f.applied > 0.0 ? -100.0 * f.load / f.applied : 0.0);
          }
        }
      }
      m->geom_friction[3 * f.geom] = mu;
    }
  }

 private:
  // Holding factor of the pad after tilting off the substrate since it was seated: the angle
  // between the seat's surface normal (pretarsus frame `xm`, row major) and the surface
  // normal `n` now; the seat follows the foot with the re-seating time constant.
  double peel(Foot &f, const mjtNum *xm, const std::array<double, 3> &n, double real_ms) const {
    std::array<double, 3> was{}, now{};
    for (int k = 0; k < 3; ++k) {
      was[static_cast<std::size_t>(k)] = xm[3 * k] * f.seat[0] + xm[3 * k + 1] * f.seat[1] + xm[3 * k + 2] * f.seat[2];
      now[static_cast<std::size_t>(k)] = xm[k] * n[0] + xm[3 + k] * n[1] + xm[6 + k] * n[2];
    }
    const double c = was[0] * n[0] + was[1] * n[1] + was[2] * n[2];
    const double angle = std::acos(std::clamp(c, -1.0, 1.0));
    const double w = 1.0 - std::exp(-real_ms / cfg_.reseat_ms);
    double len = 0.0;
    for (std::size_t k = 0; k < 3; ++k) {
      f.seat[k] += w * (now[k] - f.seat[k]);
      len += f.seat[k] * f.seat[k];
    }
    len = std::sqrt(std::max(1e-12, len));
    for (double &s : f.seat)
      s /= len;
    return std::max(0.0, 1.0 - angle * 180.0 / 3.14159265358979323846 / cfg_.peel_deg);
  }

  FootConfig cfg_;
  bool active_ = false;
  std::array<Foot, 6> feet_;
  long cap_hits_ = 0;
  bool cap_reported_ = false;
};

}  // namespace nm_fly_feet
